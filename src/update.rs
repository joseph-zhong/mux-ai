use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const REPO: &str = "joseph-zhong/mux-ai";
const REPO_URL: &str = "https://github.com/joseph-zhong/mux-ai";

pub struct UpdateOptions {
    pub version: Option<String>,
    pub from_source: bool,
    pub path: Option<PathBuf>,
    pub force: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum VersionDecision {
    AlreadyCurrent,
    Install,
}

#[derive(Debug, PartialEq, Eq)]
struct PathBinary {
    path: PathBuf,
    shadows_target: bool,
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir)
            .with_context(|| format!("creating temp directory {}", dir.display()))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn run(opts: UpdateOptions) -> Result<()> {
    let target = resolve_target_binary()?;

    if opts.from_source || opts.path.is_some() {
        update_from_source(&target, opts.path.as_deref())?;
    } else {
        update_from_release(&target, opts.version.as_deref(), opts.force)?;
    }

    warn_duplicate_binaries(&target);
    Ok(())
}

fn resolve_target_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("locating current muxai executable")?;
    fs::canonicalize(&exe).or(Ok(exe))
}

fn update_from_release(target: &Path, requested_version: Option<&str>, force: bool) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    let platform = platform_for(std::env::consts::OS, std::env::consts::ARCH)?;
    let explicit_version = requested_version.is_some();

    let tag = match requested_version {
        Some(v) => normalize_tag(v),
        None => fetch_latest_tag()?,
    };

    if evaluate_release_version(current, &tag, explicit_version, force)?
        == VersionDecision::AlreadyCurrent
    {
        println!(
            "muxai v{current} at {} is already up to date (pass --force to reinstall)",
            target.display()
        );
        return Ok(());
    }

    let tmp = TempDirGuard::new("muxai-update")?;
    let archive = asset_name(&tag, platform);
    download_release_assets(&tag, &archive, tmp.path())?;
    verify_checksum(tmp.path(), &archive)?;

    let extract = Command::new("tar")
        .args(["-xzf", &archive, "-C"])
        .arg(tmp.path())
        .current_dir(tmp.path())
        .output()
        .context("running tar to extract release archive")?;
    if !extract.status.success() {
        bail!(
            "failed to extract {archive}: {}",
            String::from_utf8_lossy(&extract.stderr).trim()
        );
    }

    let extracted = tmp.path().join("muxai");
    if !extracted.is_file() {
        bail!("release archive {archive} did not contain a 'muxai' binary");
    }

    install_binary(&extracted, target)?;
    report_installed(target, &tag);
    Ok(())
}

fn update_from_source(target: &Path, local_path: Option<&Path>) -> Result<()> {
    if !crate::agent::on_path("cargo") {
        bail!("`cargo` is not on PATH; install Rust via https://rustup.rs or run `muxai update` for a prebuilt release");
    }

    if let Some(dir) = local_path {
        let manifest = dir.join("Cargo.toml");
        if !manifest.is_file() {
            bail!(
                "{} does not contain a Cargo.toml — pass the root of a mux-ai checkout",
                dir.display()
            );
        }
        println!("building muxai from {}...", dir.display());
        let status = Command::new("cargo")
            .args(["build", "--release", "--manifest-path"])
            .arg(&manifest)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .context("running cargo build --release")?;
        if !status.success() {
            bail!("cargo build --release failed with {status}");
        }
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| dir.join("target"));
        let built = target_dir.join("release").join("muxai");
        if !built.is_file() {
            bail!("expected built binary at {}", built.display());
        }
        install_binary(&built, target)?;
        report_installed(target, "from source");
        return Ok(());
    }

    let tmp = TempDirGuard::new("muxai-source-update")?;
    println!("building muxai from {REPO_URL}...");
    let status = Command::new("cargo")
        .args(["install", "--git", REPO_URL, "--force", "--root"])
        .arg(tmp.path())
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("running cargo install --git")?;
    if !status.success() {
        bail!("cargo install --git {REPO_URL} failed with {status}");
    }
    let built = tmp.path().join("bin").join("muxai");
    if !built.is_file() {
        bail!("expected built binary at {}", built.display());
    }
    install_binary(&built, target)?;
    report_installed(target, "from source");
    Ok(())
}

fn platform_for(os: &str, arch: &str) -> Result<&'static str> {
    match (os, arch) {
        ("macos", _) => Ok("macos-universal"),
        ("linux", "x86_64") => Ok("linux-x86_64"),
        ("linux", "aarch64") => Ok("linux-aarch64"),
        _ => bail!(
            "unsupported platform {os}/{arch} for prebuilt releases (supported: macOS, Linux x86_64/aarch64); try `muxai update --from-source`"
        ),
    }
}

fn normalize_tag(version: &str) -> String {
    let trimmed = version.trim();
    if trimmed.starts_with('v') {
        trimmed.to_string()
    } else {
        format!("v{trimmed}")
    }
}

fn asset_name(tag: &str, platform: &str) -> String {
    format!("muxai-{tag}-{platform}.tar.gz")
}

fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let stripped = raw.trim().trim_start_matches(['v', 'V']);
    let core = stripped.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn evaluate_release_version(
    current: &str,
    target_tag: &str,
    explicit_version: bool,
    force: bool,
) -> Result<VersionDecision> {
    if let (Some(cur), Some(tgt)) = (parse_semver(current), parse_semver(target_tag)) {
        if tgt == cur && !force {
            return Ok(VersionDecision::AlreadyCurrent);
        }
        if tgt < cur && !explicit_version && !force {
            bail!(
                "latest published release ({target_tag}) is older than installed muxai v{current}; \
                 run `muxai update --from-source` to install from main, or pass --force to downgrade"
            );
        }
    }
    Ok(VersionDecision::Install)
}

fn parse_tag_from_json(body: &str, field: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let tag = value.get(field)?.as_str()?.trim();
    (!tag.is_empty()).then(|| tag.to_string())
}

fn fetch_latest_tag() -> Result<String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    if let Ok(out) = Command::new("curl").args(["-fsSL", &url]).output() {
        if out.status.success() {
            if let Some(tag) =
                parse_tag_from_json(&String::from_utf8_lossy(&out.stdout), "tag_name")
            {
                return Ok(tag);
            }
        }
    }

    if crate::agent::on_path("gh") {
        let out = Command::new("gh")
            .args(["release", "view", "--repo", REPO, "--json", "tagName"])
            .output()
            .context("running gh release view")?;
        if out.status.success() {
            if let Some(tag) = parse_tag_from_json(&String::from_utf8_lossy(&out.stdout), "tagName")
            {
                return Ok(tag);
            }
        }
    }

    bail!(
        "could not determine the latest release on {REPO} (check network access, or run `gh auth login` for private repos)"
    )
}

fn download_release_assets(tag: &str, archive: &str, dir: &Path) -> Result<()> {
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let checksum = format!("{archive}.sha256");
    let archive_path = dir.join(archive);
    let checksum_path = dir.join(&checksum);

    let curl_ok = |name: &str, dest: &Path| -> bool {
        Command::new("curl")
            .args(["-fsSL", "-o"])
            .arg(dest)
            .arg(format!("{base}/{name}"))
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };

    if curl_ok(archive, &archive_path) && curl_ok(&checksum, &checksum_path) {
        return Ok(());
    }

    if crate::agent::on_path("gh") {
        let out = Command::new("gh")
            .args(["release", "download", tag, "--repo", REPO, "--dir"])
            .arg(dir)
            .args(["--clobber", "--pattern", archive, "--pattern", &checksum])
            .output()
            .context("running gh release download")?;
        if out.status.success() && archive_path.is_file() && checksum_path.is_file() {
            return Ok(());
        }
    }

    bail!(
        "could not download {archive} and {checksum} from {REPO} release {tag} \
         (for private repos, run `gh auth login`)"
    )
}

fn verify_checksum(dir: &Path, archive: &str) -> Result<()> {
    let checksum_file = format!("{archive}.sha256");
    let out = if cfg!(target_os = "macos") {
        Command::new("shasum")
            .args(["-a", "256", "-c", &checksum_file])
            .current_dir(dir)
            .output()
            .context("running shasum -a 256 -c")?
    } else {
        Command::new("sha256sum")
            .args(["-c", &checksum_file])
            .current_dir(dir)
            .output()
            .context("running sha256sum -c")?
    };
    if !out.status.success() {
        bail!(
            "checksum mismatch on {archive}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Stage the new binary in the destination's directory and rename over it so the
/// replacement is atomic and works while the old binary is executing.
fn install_binary(src: &Path, dest: &Path) -> Result<()> {
    let parent = dest
        .parent()
        .with_context(|| format!("target {} has no parent directory", dest.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("creating install directory {}", parent.display()))?;

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let staged = parent.join(format!(".muxai.update.{}.{nanos}.tmp", std::process::id()));

    let write_res = (|| -> Result<()> {
        fs::copy(src, &staged)
            .with_context(|| format!("staging {} into {}", src.display(), staged.display()))?;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("setting executable permissions on {}", staged.display()))?;
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("xattr")
                .args(["-d", "com.apple.quarantine"])
                .arg(&staged)
                .output();
        }
        fs::rename(&staged, dest).with_context(|| {
            format!(
                "replacing {} (check directory write permissions)",
                dest.display()
            )
        })?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&staged);
    }
    write_res
}

fn report_installed(target: &Path, label: &str) {
    let version = Command::new(target)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    match version {
        Some(ver) => println!("installed {ver} ({label}) to {}", target.display()),
        None => println!("installed muxai ({label}) to {}", target.display()),
    }
    println!("restart any open muxai dashboards (q then muxai) to use the updated binary");
}

fn warn_duplicate_binaries(target: &Path) {
    let Some(path_env) = std::env::var_os("PATH") else {
        return;
    };
    let duplicates = other_binaries_on_path(target, &path_env);
    for other in duplicates {
        if other.shadows_target {
            eprintln!(
                "warning: {} appears earlier on PATH and shadows {}",
                other.path.display(),
                target.display()
            );
        } else {
            eprintln!(
                "warning: another muxai binary exists on PATH at {} (remove duplicates to avoid version drift)",
                other.path.display()
            );
        }
    }
}

fn other_binaries_on_path(target: &Path, path_env: &OsStr) -> Vec<PathBinary> {
    let canonical_target = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let mut seen = HashSet::new();
    let mut seen_target = false;
    let mut others = Vec::new();

    for dir in std::env::split_paths(path_env) {
        let candidate = dir.join("muxai");
        let is_exec = fs::metadata(&candidate)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
        if !is_exec {
            continue;
        }
        let canonical = fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
        if canonical == canonical_target {
            seen_target = true;
            continue;
        }
        if seen.insert(canonical) {
            others.push(PathBinary {
                path: candidate,
                shadows_target: !seen_target,
            });
        }
    }
    others
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn semver_parsing_handles_v_prefix_and_suffixes() {
        assert_eq!(parse_semver("0.7.0"), Some((0, 7, 0)));
        assert_eq!(parse_semver("v0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_semver("v1.2.3-rc.1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("1.2"), None);
        assert_eq!(parse_semver("latest"), None);
    }

    #[test]
    fn default_update_refuses_silent_downgrade() {
        let err = evaluate_release_version("0.7.0", "v0.1.0", false, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("older than installed"), "{err}");
        assert!(err.contains("--from-source"), "{err}");
    }

    #[test]
    fn downgrade_is_allowed_with_force_or_explicit_version() {
        assert_eq!(
            evaluate_release_version("0.7.0", "v0.1.0", false, true).unwrap(),
            VersionDecision::Install
        );
        assert_eq!(
            evaluate_release_version("0.7.0", "v0.1.0", true, false).unwrap(),
            VersionDecision::Install
        );
    }

    #[test]
    fn same_version_skips_unless_forced() {
        assert_eq!(
            evaluate_release_version("0.7.0", "v0.7.0", false, false).unwrap(),
            VersionDecision::AlreadyCurrent
        );
        assert_eq!(
            evaluate_release_version("0.7.0", "v0.7.0", false, true).unwrap(),
            VersionDecision::Install
        );
    }

    #[test]
    fn newer_release_triggers_install() {
        assert_eq!(
            evaluate_release_version("0.7.0", "v0.8.0", false, false).unwrap(),
            VersionDecision::Install
        );
    }

    #[test]
    fn platform_mapping_matches_release_workflow() {
        assert_eq!(platform_for("macos", "aarch64").unwrap(), "macos-universal");
        assert_eq!(platform_for("macos", "x86_64").unwrap(), "macos-universal");
        assert_eq!(platform_for("linux", "x86_64").unwrap(), "linux-x86_64");
        assert_eq!(platform_for("linux", "aarch64").unwrap(), "linux-aarch64");
        assert!(platform_for("windows", "x86_64").is_err());
        assert_eq!(
            asset_name("v0.7.0", "macos-universal"),
            "muxai-v0.7.0-macos-universal.tar.gz"
        );
    }

    #[test]
    fn parses_release_tags_from_github_and_gh_json() {
        assert_eq!(
            parse_tag_from_json(r#"{"tag_name":"v0.7.0","draft":false}"#, "tag_name"),
            Some("v0.7.0".to_string())
        );
        assert_eq!(
            parse_tag_from_json(r#"{"tagName":"v0.7.0"}"#, "tagName"),
            Some("v0.7.0".to_string())
        );
        assert_eq!(parse_tag_from_json(r#"{"tag_name":""}"#, "tag_name"), None);
        assert_eq!(parse_tag_from_json("not json", "tag_name"), None);
    }

    #[test]
    fn install_binary_atomically_replaces_existing_file() {
        let tmp = TempDirGuard::new("muxai-install-test").unwrap();
        let src = tmp.path().join("new-muxai");
        let dest = tmp.path().join("bin").join("muxai");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&dest, b"old-binary").unwrap();
        fs::write(&src, b"new-binary").unwrap();

        install_binary(&src, &dest).unwrap();

        assert_eq!(fs::read(&dest).unwrap(), b"new-binary");
        let mode = fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }

    #[test]
    fn detects_shadowing_and_trailing_duplicate_binaries_on_path() {
        let tmp = TempDirGuard::new("muxai-path-test").unwrap();
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        let third = tmp.path().join("third");
        for dir in [&first, &second, &third] {
            fs::create_dir_all(dir).unwrap();
            let bin = dir.join("muxai");
            fs::write(&bin, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let path_env: OsString = std::env::join_paths([&first, &second, &third]).unwrap();
        let target = second.join("muxai");
        let others = other_binaries_on_path(&target, &path_env);

        assert_eq!(
            others,
            vec![
                PathBinary {
                    path: first.join("muxai"),
                    shadows_target: true,
                },
                PathBinary {
                    path: third.join("muxai"),
                    shadows_target: false,
                },
            ]
        );
    }
}
