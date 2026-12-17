use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use sigstore_verify::trust_root::TrustedRoot;
use sigstore_verify::types::{Bundle, Sha256Hash};
use sigstore_verify::VerificationPolicy;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Asset name for this platform (compile-time).
fn asset_name() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "goose-aarch64-apple-darwin.tar.bz2"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "goose-x86_64-apple-darwin.tar.bz2"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "goose-x86_64-unknown-linux-gnu.tar.bz2"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "goose-aarch64-unknown-linux-gnu.tar.bz2"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "goose-x86_64-pc-windows-msvc.zip"
    }
}

/// Binary name for this platform.
fn binary_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "goose.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "goose"
    }
}

// ---------------------------------------------------------------------------
// Sigstore / SLSA provenance verification
// ---------------------------------------------------------------------------

/// Compute the SHA-256 hex digest of a byte slice.
fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

#[derive(serde::Deserialize)]
struct AttestationResponse {
    attestations: Vec<AttestationEntry>,
}

#[derive(serde::Deserialize)]
struct AttestationEntry {
    bundle: serde_json::Value,
}

const GITHUB_ACTIONS_ISSUER: &str = "https://token.actions.githubusercontent.com";

async fn fetch_attestations(digest: &str, token: Option<&str>) -> Result<Vec<serde_json::Value>> {
    let url = format!(
        "https://api.github.com/repos/aaif-goose/goose/attestations/sha256:{digest}\
         ?per_page=30&predicate_type=https://slsa.dev/provenance/v1"
    );

    let client = reqwest::Client::new();
    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "goose-cli");

    if let Some(tok) = token {
        req = req.header("Authorization", format!("Bearer {tok}"));
    }

    let resp = req.send().await.context("Failed to fetch attestations")?;

    if !resp.status().is_success() {
        bail!("GitHub attestation API returned HTTP {}", resp.status());
    }

    let body: AttestationResponse = resp
        .json()
        .await
        .context("Failed to parse attestation response")?;

    Ok(body.attestations.into_iter().map(|a| a.bundle).collect())
}

// Verify a single attestation bundle against the artifact digest and workflow.
fn verify_bundle(
    bundle_json: &serde_json::Value,
    artifact_digest: Sha256Hash,
    policy: &VerificationPolicy,
    trusted_root: &TrustedRoot,
    workflow: &str,
) -> Result<()> {
    let bundle_str = serde_json::to_string(bundle_json)?;
    let bundle = Bundle::from_json(&bundle_str)
        .map_err(|e| anyhow::anyhow!("Failed to parse bundle: {e}"))?;

    // sigstore-verify 0.11 removed `VerificationResult::success`: the type carries
    // no failure signal at all (identity/issuer/integrated_time/warnings), and a
    // failed verification is returned as `Err`. The `?` above is therefore the
    // whole gate — an `Ok` here means the bundle verified against the trusted root.
    let result = sigstore_verify::verify(artifact_digest, &bundle, policy, trusted_root)
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let identity = result
        .identity
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("No identity in certificate"))?;

    let expected = format!("/.github/workflows/{workflow}");
    if !identity.contains(&expected) {
        bail!("Workflow mismatch: expected {workflow}, got {identity}");
    }

    Ok(())
}

/// Returns `Ok(true)` verified, `Ok(false)` skipped (soft warning), `Err` hard failure.
async fn verify_provenance(archive_data: &[u8], tag: &str) -> Result<bool> {
    let digest = sha256_hex(archive_data);
    println!("Archive SHA-256: {digest}");

    let workflow = match tag {
        "canary" => "canary.yml",
        _ => "release.yml",
    };

    let token = env::var("GITHUB_TOKEN")
        .ok()
        .or_else(|| env::var("GH_TOKEN").ok());

    println!("Verifying SLSA provenance via Sigstore...");

    let bundles = match fetch_attestations(&digest, token.as_deref()).await {
        Ok(b) if b.is_empty() => {
            eprintln!(
                "Warning: No Sigstore attestation found for this build. \
                 This may be expected for canary or nightly builds."
            );
            return Ok(false);
        }
        Ok(b) => b,
        Err(e) => {
            eprintln!(
                "Warning: Sigstore provenance check could not complete: {e}\n\
                 This may be expected for releases published before provenance \
                 attestations were enabled."
            );
            return Ok(false);
        }
    };

    let trusted_root = TrustedRoot::production()
        .await
        .context("Failed to load Sigstore trusted root")?;
    let policy = VerificationPolicy::with_issuer(GITHUB_ACTIONS_ISSUER);
    let artifact_digest =
        Sha256Hash::from_hex(&digest).context("Failed to parse artifact digest")?;

    // One passing attestation is sufficient.
    let mut last_err = None;
    for bundle_json in &bundles {
        match verify_bundle(
            bundle_json,
            artifact_digest,
            &policy,
            &trusted_root,
            workflow,
        ) {
            Ok(()) => {
                println!("Sigstore provenance verification passed.");
                return Ok(true);
            }
            Err(e) => last_err = Some(e),
        }
    }

    Err(anyhow::anyhow!(
        "Sigstore verification failed: {}\n\nAborting update due to security check failure.",
        last_err.unwrap()
    ))
}

/// The inherited updater targets upstream Goose. Never replace Permagent with it.
pub async fn update(canary: bool, reconfigure: bool) -> Result<()> {
    let _ = (canary, reconfigure);
    bail!(
        "Self-update is disabled. For Permagent Terminal, verify the latest archive and run \
         its ./install.sh again in the same installation directory. For a desktop-managed \
         CLI, update the Permagent app. No files were changed."
    )
}

/// The inherited upstream-goose updater, kept for reference until Permagent
/// has its own release channel. Never call it: it installs goose, not
/// Permagent.
///
/// Downloads the platform-appropriate archive from GitHub releases, verifies
/// its SLSA provenance via Sigstore, extracts it with path-traversal
/// hardening, and replaces the current binary in-place.
#[allow(dead_code)]
async fn update_from_upstream_goose(canary: bool, reconfigure: bool) -> Result<()> {
    #[cfg(feature = "disable-update")]
    {
        bail!("Update is disabled in this build.");
    }

    #[cfg(not(feature = "disable-update"))]
    {
        let tag = if canary { "canary" } else { "stable" };
        let asset = asset_name();
        let url = format!("https://github.com/aaif-goose/goose/releases/download/{tag}/{asset}");

        println!("Downloading {asset} from {tag} release...");

        // --- Download -----------------------------------------------------------
        let response = reqwest::get(&url)
            .await
            .context("Failed to download release archive")?;

        if !response.status().is_success() {
            bail!(
                "Download failed with HTTP status {}. URL: {}",
                response.status(),
                url
            );
        }

        let bytes = response
            .bytes()
            .await
            .context("Failed to read response body")?;

        println!("Downloaded {} bytes.", bytes.len());

        // --- Verify SLSA provenance via Sigstore --------------------------------
        let provenance_verified = verify_provenance(&bytes, tag).await?;

        // --- Extract to temp dir (hardened against path traversal) --------------
        let tmp_dir = tempfile::tempdir().context("Failed to create temp directory")?;

        #[cfg(target_os = "windows")]
        extract_zip(&bytes, tmp_dir.path())?;

        #[cfg(not(target_os = "windows"))]
        extract_tar_bz2(&bytes, tmp_dir.path())?;

        // --- Locate the binary in the extracted archive -------------------------
        let binary = binary_name();
        let extracted_binary = find_binary(tmp_dir.path(), binary)
            .with_context(|| format!("Could not find {binary} in extracted archive"))?;

        // --- Replace the current binary -----------------------------------------
        let current_exe =
            env::current_exe().context("Failed to determine current executable path")?;

        replace_binary(&extracted_binary, &current_exe)
            .context("Failed to replace current binary")?;

        // --- Copy DLLs on Windows -----------------------------------------------
        #[cfg(target_os = "windows")]
        copy_dlls(&extracted_binary, &current_exe)?;

        if provenance_verified {
            println!("goose updated successfully (verified with Sigstore SLSA provenance).");
        } else {
            println!("goose updated successfully.");
        }

        // --- Reconfigure if requested -------------------------------------------
        if reconfigure {
            println!("Running permagent configure...");
            let status = Command::new(current_exe)
                .arg("configure")
                .status()
                .context("Failed to run permagent configure")?;
            if !status.success() {
                eprintln!("Warning: permagent configure exited with {status}");
            }
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Archive extraction
// ---------------------------------------------------------------------------

/// Upper bounds for a downloaded update zip. The real archive holds a few
/// hundred MiB at most (the binary plus DLLs); anything past these limits is
/// treated as hostile rather than extracted.
#[cfg(any(target_os = "windows", test))]
const MAX_ZIP_ENTRIES: usize = 4096;
#[cfg(any(target_os = "windows", test))]
const MAX_ZIP_ENTRY_BYTES: u64 = 1024 * 1024 * 1024;
#[cfg(any(target_os = "windows", test))]
const MAX_ZIP_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The three zip limits as one value, so tests can use small ones.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy)]
struct ZipLimits {
    entries: usize,
    entry_bytes: u64,
    total_bytes: u64,
}

#[cfg(any(target_os = "windows", test))]
const ZIP_LIMITS: ZipLimits = ZipLimits {
    entries: MAX_ZIP_ENTRIES,
    entry_bytes: MAX_ZIP_ENTRY_BYTES,
    total_bytes: MAX_ZIP_TOTAL_BYTES,
};

/// Copy at most `limit` bytes. One extra byte is requested so a stream that
/// outgrows its declared size is rejected instead of silently truncated.
#[cfg(any(target_os = "windows", test))]
fn copy_capped(
    reader: &mut impl std::io::Read,
    writer: &mut impl std::io::Write,
    limit: u64,
) -> Result<u64> {
    use std::io::Read;
    let copied = std::io::copy(&mut reader.take(limit.saturating_add(1)), writer)?;
    if copied > limit {
        bail!("exceeds the {limit} byte extraction limit");
    }
    Ok(copied)
}

/// Reject entry names that are not plain relative paths, judged on the raw
/// bytes before any library normalisation: empty names, NUL bytes, leading
/// `/` or `\`, Windows drive prefixes, UNC paths, and `..` components with
/// either separator.
#[cfg(any(target_os = "windows", test))]
fn validate_zip_entry_name(raw: &[u8]) -> Result<()> {
    if raw.is_empty() {
        bail!("empty name");
    }
    if raw.contains(&0) {
        bail!("name contains a NUL byte");
    }
    if matches!(raw[0], b'/' | b'\\') {
        bail!("absolute or UNC path");
    }
    if raw.len() >= 2 && raw[0].is_ascii_alphabetic() && raw[1] == b':' {
        bail!("drive prefix");
    }
    if raw.split(|b| matches!(b, b'/' | b'\\')).any(|c| c == b"..") {
        bail!("parent directory component");
    }
    Ok(())
}

/// Extract a .zip archive with path-traversal hardening (Windows).
///
/// Iterates entries individually and uses `enclosed_name()` to reject any
/// path that escapes the destination directory (zip-slip protection). Symlink
/// entries are refused outright, and the entry count, per-entry size and
/// total size are capped by what is actually decompressed, not by the sizes
/// the archive declares. This never calls `ZipArchive::extract`.
#[cfg(any(target_os = "windows", test))]
fn extract_zip(data: &[u8], dest: &Path) -> Result<()> {
    extract_zip_with_limits(data, dest, ZIP_LIMITS)
}

#[cfg(any(target_os = "windows", test))]
fn extract_zip_with_limits(data: &[u8], dest: &Path, limits: ZipLimits) -> Result<()> {
    use std::io::Cursor;
    let cursor = Cursor::new(data);
    let mut archive = zip::ZipArchive::new(cursor).context("Failed to open zip archive")?;

    if archive.len() > limits.entries {
        bail!(
            "Zip archive has too many entries ({} > {})",
            archive.len(),
            limits.entries
        );
    }

    // zip 9 collapses entries that share a name into one, so `len()` and the
    // loops below never see the duplicates. Refuse such an archive outright.
    if archive.has_duplicate_names() {
        bail!("Zip archive has a duplicate entry name");
    }

    // First pass: judge every entry before anything is written, so a refused
    // archive leaves nothing behind.
    let mut seen = std::collections::HashSet::new();
    for i in 0..archive.len() {
        // `by_index_raw` does not try to decrypt, so an encrypted entry reaches
        // the explicit refusal below instead of failing as a missing password.
        let entry = archive
            .by_index_raw(i)
            .with_context(|| format!("Failed to read zip entry at index {i}"))?;
        let name = String::from_utf8_lossy(entry.name_raw()).into_owned();
        validate_zip_entry_name(entry.name_raw())
            .with_context(|| format!("Unsafe zip entry name {name:?}"))?;
        if entry.is_symlink() {
            bail!("Zip entry is a symbolic link: {name}");
        }
        if entry.encrypted() {
            bail!("Zip entry is encrypted: {name}");
        }
        // Judge duplicates by where the entry would land, not by its raw
        // name: `A.txt` and `a.txt` are one file on a case-insensitive
        // volume, and `d/./x` and `d/x` are one path.
        let Some(enclosed) = entry.enclosed_name() else {
            bail!("Zip entry has unsafe path: {name}");
        };
        let landing = enclosed.to_string_lossy().to_lowercase();
        if !seen.insert(landing.trim_end_matches('/').to_string()) {
            bail!("Zip archive has a duplicate entry: {name}");
        }
        if entry.size() > limits.entry_bytes {
            bail!(
                "Zip entry {name} declares {} bytes, over the {} byte limit",
                entry.size(),
                limits.entry_bytes
            );
        }
    }

    let mut total_bytes: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .with_context(|| format!("Failed to read zip entry at index {i}"))?;

        let safe_path = match entry.enclosed_name() {
            Some(p) => p.to_owned(),
            None => bail!(
                "Zip entry has unsafe path: {}",
                String::from_utf8_lossy(entry.name_raw())
            ),
        };

        let target = dest.join(&safe_path);

        if entry.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let remaining = limits.total_bytes.saturating_sub(total_bytes);
            let limit = limits.entry_bytes.min(remaining);
            let mut out = fs::File::create(&target)?;
            let copied = copy_capped(&mut entry, &mut out, limit).with_context(|| {
                format!(
                    "Zip entry {} (entry limit {}, total limit {})",
                    String::from_utf8_lossy(entry.name_raw()),
                    limits.entry_bytes,
                    limits.total_bytes
                )
            })?;
            total_bytes += copied;
        }
    }

    Ok(())
}

/// Validate that an archive entry path is safe (no absolute paths, no `..`).
fn validate_entry_path(path: &Path) -> Result<()> {
    if path.is_absolute() {
        bail!("Tar entry has absolute path: {}", path.display());
    }
    for component in path.components() {
        if matches!(component, std::path::Component::ParentDir) {
            bail!("Tar entry contains path traversal: {}", path.display());
        }
    }
    Ok(())
}

/// Extract a .tar.bz2 archive with path-traversal hardening (macOS / Linux).
///
/// Iterates entries individually, rejecting any entry whose path is absolute
/// or contains `..` components (tar-slip protection).
#[cfg(not(target_os = "windows"))]
fn extract_tar_bz2(data: &[u8], dest: &Path) -> Result<()> {
    use bzip2::read::BzDecoder;
    let decoder = BzDecoder::new(data);
    let mut archive = tar::Archive::new(decoder);

    for entry in archive.entries().context("Failed to read tar entries")? {
        let mut entry = entry.context("Failed to read tar entry")?;
        let path = entry
            .path()
            .context("Failed to read entry path")?
            .into_owned();

        validate_entry_path(&path)?;

        // Block symlinks and hardlinks whose targets escape the destination directory.
        // Use entry.link_name() (not entry.header().link_name()) so GNU/PAX extended
        // metadata (linkpath) is resolved; the header field alone may be truncated.
        let link_target_opt = entry
            .link_name()
            .context("Failed to read link name from tar entry")?;
        if let Some(link_target) = link_target_opt {
            validate_entry_path(&link_target)?;
        }

        let target = dest.join(&path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }

        entry
            .unpack(&target)
            .with_context(|| format!("Failed to extract: {}", path.display()))?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Binary location
// ---------------------------------------------------------------------------

/// Find the binary inside the extracted archive.
///
/// The archive may place it in:
///   1. A `goose-package/` subdirectory (Windows releases)
///   2. Directly at the top level
///   3. In some other single subdirectory
fn find_binary(extract_dir: &Path, binary_name: &str) -> Option<PathBuf> {
    // 1. Check goose-package subdir (matches download_cli.sh / download_cli.ps1)
    let package_dir = extract_dir.join("goose-package");
    if package_dir.is_dir() {
        let p = package_dir.join(binary_name);
        if p.exists() {
            return Some(p);
        }
    }

    // 2. Check top level
    let p = extract_dir.join(binary_name);
    if p.exists() {
        return Some(p);
    }

    // 3. Search one level of subdirectories
    if let Ok(entries) = fs::read_dir(extract_dir) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                let candidate = entry.path().join(binary_name);
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Binary replacement
// ---------------------------------------------------------------------------

/// Replace the current binary with the newly downloaded one.
///
/// On Windows we must rename the running exe (Windows allows rename but not
/// delete/overwrite of a locked file) then copy the new file in.
///
/// On Unix we can simply copy over the existing binary.
fn replace_binary(new_binary: &Path, current_exe: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let old_exe = current_exe.with_extension("exe.old");

        // Clean up leftover from a previous update
        if old_exe.exists() {
            fs::remove_file(&old_exe).with_context(|| {
                format!(
                    "Failed to remove old backup {}. Is another goose process running?",
                    old_exe.display()
                )
            })?;
        }

        // Rename the running binary out of the way
        fs::rename(current_exe, &old_exe).with_context(|| {
            format!(
                "Failed to rename running binary to {}. Try closing Goose Desktop if it's open.",
                old_exe.display()
            )
        })?;

        // Copy the new binary into place
        fs::copy(new_binary, current_exe).with_context(|| {
            // Try to restore the old binary
            let _ = fs::rename(&old_exe, current_exe);
            format!("Failed to copy new binary to {}", current_exe.display())
        })?;
    }

    #[cfg(not(target_os = "windows"))]
    {
        let old_exe = current_exe.with_extension("old");

        // Rename current binary to avoid ETXTBSY on Linux
        if current_exe.exists() {
            fs::rename(current_exe, &old_exe).with_context(|| {
                format!("Failed to rename {} before update", current_exe.display())
            })?;
        }

        if let Err(e) = fs::copy(new_binary, current_exe) {
            // Restore old binary if copy fails
            let _ = fs::rename(&old_exe, current_exe);
            return Err(e).with_context(|| {
                format!("Failed to copy new binary to {}", current_exe.display())
            });
        }

        // Delete the old backup binary
        let _ = fs::remove_file(&old_exe);

        // Ensure the binary is executable
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(current_exe)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(current_exe, perms)?;
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// DLL handling (Windows only)
// ---------------------------------------------------------------------------

/// Copy any .dll files from the extracted archive alongside the installed binary.
/// Windows GNU builds ship with libgcc, libstdc++, libwinpthread DLLs.
#[cfg(target_os = "windows")]
fn copy_dlls(extracted_binary: &Path, current_exe: &Path) -> Result<()> {
    let source_dir = extracted_binary
        .parent()
        .context("Extracted binary has no parent directory")?;
    let dest_dir = current_exe
        .parent()
        .context("Current executable has no parent directory")?;

    if let Ok(entries) = fs::read_dir(source_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(ext) = path.extension() {
                if ext.eq_ignore_ascii_case("dll") {
                    let file_name = path.file_name().unwrap();
                    let dest = dest_dir.join(file_name);
                    // Remove existing DLL first (it may be locked by another process)
                    if dest.exists() {
                        let _ = fs::remove_file(&dest);
                    }
                    fs::copy(&path, &dest).with_context(|| {
                        format!("Failed to copy {} to {}", path.display(), dest.display())
                    })?;
                    println!("  Copied {}", file_name.to_string_lossy());
                }
            }
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_asset_name_valid() {
        let name = asset_name();
        assert!(!name.is_empty());
        assert!(name.starts_with("goose-"));
        #[cfg(target_os = "windows")]
        assert!(name.ends_with(".zip"));
        #[cfg(not(target_os = "windows"))]
        assert!(name.ends_with(".tar.bz2"));
    }

    #[test]
    fn test_binary_name() {
        let name = binary_name();
        #[cfg(target_os = "windows")]
        assert_eq!(name, "goose.exe");
        #[cfg(not(target_os = "windows"))]
        assert_eq!(name, "goose");
    }

    /// The command must never fetch or install upstream goose.
    #[tokio::test]
    async fn update_refuses_and_explains_both_installation_paths() {
        for (canary, reconfigure) in [(false, false), (false, true), (true, false), (true, true)] {
            let err = update(canary, reconfigure)
                .await
                .expect_err("update must refuse");
            let msg = err.to_string();
            assert!(msg.contains("Self-update is disabled"), "{msg}");
            assert!(msg.contains("verify the latest archive"), "{msg}");
            assert!(msg.contains("./install.sh"), "{msg}");
            assert!(msg.contains("update the Permagent app"), "{msg}");
            assert!(msg.contains("No files were changed"), "{msg}");
        }
    }

    #[test]
    fn test_find_binary_in_package_subdir() {
        let tmp = tempdir().unwrap();
        let pkg = tmp.path().join("goose-package");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join(binary_name()), b"fake").unwrap();

        let found = find_binary(tmp.path(), binary_name());
        assert!(found.is_some());
        assert!(found.unwrap().ends_with(binary_name()));
    }

    #[test]
    fn test_find_binary_top_level() {
        let tmp = tempdir().unwrap();
        fs::write(tmp.path().join(binary_name()), b"fake").unwrap();

        let found = find_binary(tmp.path(), binary_name());
        assert!(found.is_some());
        assert_eq!(found.unwrap(), tmp.path().join(binary_name()));
    }

    #[test]
    fn test_find_binary_nested_subdir() {
        let tmp = tempdir().unwrap();
        let nested = tmp.path().join("some-dir");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join(binary_name()), b"fake").unwrap();

        let found = find_binary(tmp.path(), binary_name());
        assert!(found.is_some());
    }

    #[test]
    fn test_find_binary_not_found() {
        let tmp = tempdir().unwrap();
        let found = find_binary(tmp.path(), binary_name());
        assert!(found.is_none());
    }

    #[test]
    fn test_replace_binary_basic() {
        let tmp = tempdir().unwrap();
        let new_bin = tmp.path().join("new_goose");
        let current = tmp.path().join("current_goose");

        fs::write(&new_bin, b"new version").unwrap();
        fs::write(&current, b"old version").unwrap();

        replace_binary(&new_bin, &current).unwrap();

        let content = fs::read_to_string(&current).unwrap();
        assert_eq!(content, "new version");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_replace_binary_windows_rename_away() {
        let tmp = tempdir().unwrap();
        let current = tmp.path().join("goose.exe");
        let new_bin = tmp.path().join("new_goose.exe");

        fs::write(&current, b"old version").unwrap();
        fs::write(&new_bin, b"new version").unwrap();

        replace_binary(&new_bin, &current).unwrap();

        // Current should now have new content
        let content = fs::read_to_string(&current).unwrap();
        assert_eq!(content, "new version");

        // Old backup should exist
        let old = current.with_extension("exe.old");
        assert!(old.exists());
        let old_content = fs::read_to_string(&old).unwrap();
        assert_eq!(old_content, "old version");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_replace_binary_windows_cleanup_old() {
        let tmp = tempdir().unwrap();
        let current = tmp.path().join("goose.exe");
        let old = current.with_extension("exe.old");
        let new_bin = tmp.path().join("new_goose.exe");

        // Simulate a previous update left .old behind
        fs::write(&current, b"version 2").unwrap();
        fs::write(&old, b"version 1").unwrap();
        fs::write(&new_bin, b"version 3").unwrap();

        replace_binary(&new_bin, &current).unwrap();

        let content = fs::read_to_string(&current).unwrap();
        assert_eq!(content, "version 3");

        // Old should now contain version 2 (not version 1)
        let old_content = fs::read_to_string(&old).unwrap();
        assert_eq!(old_content, "version 2");
    }

    #[test]
    fn test_extract_zip_with_package_dir() {
        use std::io::Cursor;
        use std::io::Write;

        let tmp = tempdir().unwrap();

        // Create a zip in memory with goose-package/ structure
        let mut buf = Vec::new();
        {
            let cursor = Cursor::new(&mut buf);
            let mut writer = zip::ZipWriter::new(cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);

            writer.add_directory("goose-package/", options).unwrap();
            writer
                .start_file("goose-package/goose.exe", options)
                .unwrap();
            writer.write_all(b"fake goose binary").unwrap();
            writer
                .start_file("goose-package/libtest.dll", options)
                .unwrap();
            writer.write_all(b"fake dll").unwrap();
            writer.finish().unwrap();
        }

        extract_zip(&buf, tmp.path()).unwrap();

        let binary = find_binary(tmp.path(), "goose.exe");
        assert!(binary.is_some());

        let content = fs::read_to_string(binary.unwrap()).unwrap();
        assert_eq!(content, "fake goose binary");

        // DLL should be in goose-package too
        assert!(tmp.path().join("goose-package/libtest.dll").exists());
    }

    fn zip_with(build: impl FnOnce(&mut zip::ZipWriter<std::io::Cursor<&mut Vec<u8>>>)) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            build(&mut writer);
            writer.finish().unwrap();
        }
        buf
    }

    #[test]
    fn test_extract_zip_rejects_path_traversal() {
        use std::io::Write;
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let data = zip_with(|w| {
            let options = zip::write::SimpleFileOptions::default();
            w.start_file("../escaped.txt", options).unwrap();
            w.write_all(b"pwned").unwrap();
        });
        assert!(extract_zip(&data, &dest).is_err());
        assert!(!tmp.path().join("escaped.txt").exists());
    }

    fn assert_refused_and_nothing_written(names: &[&str]) {
        use std::io::Write;
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let data = zip_with(|w| {
            let options = zip::write::SimpleFileOptions::default();
            // A harmless file first: a refused archive must not leave it behind.
            w.start_file("ok.txt", options).unwrap();
            w.write_all(b"fine").unwrap();
            for name in names {
                w.start_file(*name, options).unwrap();
                w.write_all(b"pwned").unwrap();
            }
        });
        assert!(
            extract_zip(&data, &dest).is_err(),
            "{names:?} must be refused"
        );
        assert!(fs::read_dir(&dest).unwrap().next().is_none());
        assert!(!tmp.path().join("outside.txt").exists());
    }

    #[test]
    fn test_extract_zip_rejects_absolute_path() {
        let tmp = tempdir().unwrap();
        let outside = tmp.path().join("outside.txt");
        assert_refused_and_nothing_written(&[&outside.to_string_lossy()]);
        assert!(!outside.exists());
        assert_refused_and_nothing_written(&["/etc/outside.txt"]);
    }

    #[test]
    fn test_extract_zip_rejects_hostile_names() {
        assert_refused_and_nothing_written(&["a/../../outside.txt"]);
        assert_refused_and_nothing_written(&["..\\outside.txt"]);
        assert_refused_and_nothing_written(&["\\outside.txt"]);
        assert_refused_and_nothing_written(&["a\\..\\..\\outside.txt"]);
        assert_refused_and_nothing_written(&["C:\\outside.txt"]);
        assert_refused_and_nothing_written(&["c:outside.txt"]);
        assert_refused_and_nothing_written(&["\\\\server\\share\\outside.txt"]);
        assert_refused_and_nothing_written(&["//server/share/outside.txt"]);
        assert_refused_and_nothing_written(&["nul\0byte.txt"]);
    }

    #[test]
    fn test_extract_zip_still_extracts_nested_paths() {
        use std::io::Write;
        let tmp = tempdir().unwrap();
        let data = zip_with(|w| {
            let options = zip::write::SimpleFileOptions::default();
            w.add_directory("goose-package/lib/", options).unwrap();
            w.start_file("goose-package/lib/a.dll", options).unwrap();
            w.write_all(b"dll").unwrap();
            w.start_file("goose-package/goose.exe", options).unwrap();
            w.write_all(b"exe").unwrap();
        });
        extract_zip(&data, tmp.path()).unwrap();
        assert_eq!(
            fs::read(tmp.path().join("goose-package/lib/a.dll")).unwrap(),
            b"dll"
        );
        assert_eq!(
            fs::read(tmp.path().join("goose-package/goose.exe")).unwrap(),
            b"exe"
        );
    }

    #[test]
    fn test_extract_zip_rejects_symlink_entry() {
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let data = zip_with(|w| {
            let options = zip::write::SimpleFileOptions::default();
            w.add_symlink("link", "/etc/passwd", options).unwrap();
        });
        let err = extract_zip(&data, &dest).unwrap_err();
        assert!(err.to_string().contains("symbolic link"), "{err}");
        assert!(fs::symlink_metadata(dest.join("link")).is_err());
    }

    /// Overwrite the 32-bit uncompressed-size field of the first entry in both
    /// its local header and its central-directory record.
    fn patch_declared_size(data: &[u8], size: u32) -> Vec<u8> {
        let mut out = data.to_vec();
        let local = out
            .windows(4)
            .position(|w| w == b"PK\x03\x04")
            .expect("local header");
        out[local + 22..local + 26].copy_from_slice(&size.to_le_bytes());
        let central = out
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("central header");
        out[central + 24..central + 28].copy_from_slice(&size.to_le_bytes());
        out
    }

    #[test]
    fn test_extract_zip_rejects_oversized_declared_size() {
        use std::io::Write;
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let data = zip_with(|w| {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("big.bin", options).unwrap();
            w.write_all(b"tiny").unwrap();
        });
        // Declare ~4 GiB for an entry that holds four bytes.
        let patched = patch_declared_size(&data, 0xFFFF_FFF0);
        let err = extract_zip(&patched, &dest).unwrap_err();
        assert!(err.to_string().contains("byte limit"), "{err:#}");
        assert!(!dest.join("big.bin").exists());
    }

    #[test]
    fn test_extract_zip_rejects_too_many_entries() {
        use std::io::Write;
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let data = zip_with(|w| {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for i in 0..=MAX_ZIP_ENTRIES {
                w.start_file(format!("f{i}"), options).unwrap();
                w.write_all(b"x").unwrap();
            }
        });
        let err = extract_zip(&data, &dest).unwrap_err();
        assert!(err.to_string().contains("too many entries"), "{err:#}");
        assert!(fs::read_dir(&dest).unwrap().next().is_none());
    }

    fn small_zip_limits() -> ZipLimits {
        ZipLimits {
            entries: 8,
            entry_bytes: 1024,
            total_bytes: 1500,
        }
    }

    fn stored_zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        use std::io::Write;
        zip_with(|w| {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (name, data) in entries {
                w.start_file(*name, options).unwrap();
                w.write_all(data).unwrap();
            }
        })
    }

    #[test]
    fn test_copy_capped_rejects_a_stream_one_byte_over() {
        let mut sink = Vec::new();
        let mut over = std::io::Cursor::new(vec![7u8; 11]);
        assert!(copy_capped(&mut over, &mut sink, 10).is_err());
        let mut sink = Vec::new();
        let mut exact = std::io::Cursor::new(vec![7u8; 10]);
        assert_eq!(copy_capped(&mut exact, &mut sink, 10).unwrap(), 10);
        assert_eq!(sink.len(), 10);
        // The limit is enforced while copying: never more than limit + 1.
        let mut sink = Vec::new();
        let mut endless = std::io::repeat(1);
        assert!(copy_capped(&mut endless, &mut sink, 4096).is_err());
        assert_eq!(sink.len(), 4097);
    }

    #[test]
    fn test_extract_zip_measures_what_is_really_written() {
        use std::io::Write;
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        // An honest 1 MiB entry that claims to be 10 bytes.
        let data = zip_with(|w| {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("liar.bin", options).unwrap();
            w.write_all(&vec![0u8; 1 << 20]).unwrap();
        });
        let patched = patch_declared_size(&data, 10);
        let err = extract_zip_with_limits(&patched, &dest, small_zip_limits()).unwrap_err();
        // zip 9 enforces the declared size itself ("File is larger than its
        // declared uncompressed size"); our own copy cap is the second line.
        let message = format!("{err:#}");
        assert!(
            message.contains("exceeds the") || message.contains("larger than its declared"),
            "refused for the wrong reason: {message}"
        );
        assert!(
            !dest.join("liar.bin").exists()
                || fs::metadata(dest.join("liar.bin")).unwrap().len() <= 1025
        );
    }

    #[test]
    fn test_extract_zip_bounds_the_total() {
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let data = stored_zip(&[("a", vec![1u8; 800]), ("b", vec![2u8; 800])]);
        let err = extract_zip_with_limits(&data, &dest, small_zip_limits()).unwrap_err();
        assert!(format!("{err:#}").contains("exceeds the"), "{err:#}");
    }

    #[test]
    fn test_extract_zip_refuses_entries_that_land_on_the_same_path() {
        for (first, second) in [("A.txt", "a.txt"), ("d/x", "d/./x"), ("Dir/x", "dir/X")] {
            let tmp = tempdir().unwrap();
            let dest = tmp.path().join("dest");
            fs::create_dir_all(&dest).unwrap();
            let data = stored_zip(&[(first, b"one".to_vec()), (second, b"two".to_vec())]);
            let err = extract_zip(&data, &dest).unwrap_err();
            assert!(
                err.to_string().contains("duplicate"),
                "{first} / {second}: {err:#}"
            );
            assert!(fs::read_dir(&dest).unwrap().next().is_none());
        }
    }

    #[test]
    fn test_extract_zip_refuses_duplicate_entry_names() {
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let data = stored_zip(&[("a.txt", b"first".to_vec()), ("b.txt", b"second".to_vec())]);
        // Rename the second entry in both headers; ZipWriter itself would not
        // let us write two entries with one name.
        let mut patched = data.clone();
        let mut renamed = 0;
        for at in 0..patched.len() - 5 {
            if &patched[at..at + 5] == b"b.txt" {
                patched[at..at + 5].copy_from_slice(b"a.txt");
                renamed += 1;
            }
        }
        assert_eq!(renamed, 2, "local and central header");
        let err = extract_zip(&patched, &dest).unwrap_err();
        assert!(err.to_string().contains("duplicate"), "{err:#}");
        assert!(fs::read_dir(&dest).unwrap().next().is_none());
    }

    #[test]
    fn test_extract_zip_refuses_encrypted_entries() {
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let mut data = stored_zip(&[("secret.txt", b"hello".to_vec())]);
        // General-purpose flag bit 0 (encrypted) in both headers.
        let local = data.windows(4).position(|w| w == b"PK\x03\x04").unwrap();
        data[local + 6] |= 1;
        let central = data.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        data[central + 8] |= 1;
        let err = extract_zip(&data, &dest).unwrap_err();
        assert!(err.to_string().contains("is encrypted"), "{err:#}");
        assert!(fs::read_dir(&dest).unwrap().next().is_none());
    }

    // -----------------------------------------------------------------------
    // SHA-256 digest tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_sha256_hex_known_value() {
        let digest = sha256_hex(b"hello world");
        assert_eq!(
            digest,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
    }

    #[test]
    fn test_sha256_hex_empty() {
        let digest = sha256_hex(b"");
        assert_eq!(
            digest,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    // -----------------------------------------------------------------------
    // Path validation and extraction hardening tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_validate_entry_path_accepts_safe_paths() {
        assert!(validate_entry_path(Path::new("goose")).is_ok());
        assert!(validate_entry_path(Path::new("goose-package/goose")).is_ok());
        assert!(validate_entry_path(Path::new("subdir/nested/file.txt")).is_ok());
    }

    #[test]
    fn test_validate_entry_path_rejects_absolute() {
        let result = validate_entry_path(Path::new("/etc/malicious"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("absolute path"));
    }

    #[test]
    fn test_validate_entry_path_rejects_traversal() {
        let result = validate_entry_path(Path::new("../../escape.txt"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("path traversal"));
    }

    #[test]
    fn test_validate_entry_path_rejects_nested_traversal() {
        let result = validate_entry_path(Path::new("safe/../../escape"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("path traversal"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn test_extract_tar_bz2_safe_archive() {
        use bzip2::write::BzEncoder;
        use bzip2::Compression;

        let tmp = tempdir().unwrap();

        let mut builder_buf = Vec::new();
        {
            let encoder = BzEncoder::new(&mut builder_buf, Compression::default());
            let mut builder = tar::Builder::new(encoder);

            let data = b"goose binary content";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "goose-package/goose", &data[..])
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }

        extract_tar_bz2(&builder_buf, tmp.path()).unwrap();

        let extracted = tmp.path().join("goose-package/goose");
        assert!(extracted.exists());
        assert_eq!(
            fs::read_to_string(extracted).unwrap(),
            "goose binary content"
        );
    }

    // -----------------------------------------------------------------------
    // Sigstore provenance verification test
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn test_verify_provenance_warns_on_missing_attestation() {
        let result = verify_provenance(b"not a real archive", "stable").await;
        // Network failures and missing attestations are soft warnings: Ok(false), not hard errors.
        assert_eq!(
            result.ok(),
            Some(false),
            "verify_provenance should return Ok(false) when attestations cannot be fetched"
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn test_extract_tar_bz2_blocks_symlink_escape() {
        use bzip2::write::BzEncoder;
        use bzip2::Compression;

        let tmp = tempdir().unwrap();

        let mut builder_buf = Vec::new();
        {
            let encoder = BzEncoder::new(&mut builder_buf, Compression::default());
            let mut builder = tar::Builder::new(encoder);

            let mut header = tar::Header::new_gnu();
            header.set_size(0);
            header.set_mode(0o777);
            header.set_cksum();
            // Symlink whose target escapes the destination directory.
            builder
                .append_link(&mut header, "evil_link", "../../etc/passwd")
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }

        let result = extract_tar_bz2(&builder_buf, tmp.path());
        assert!(
            result.is_err(),
            "extraction should fail when a symlink target escapes the destination"
        );
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("path traversal"),
            "error should mention path traversal, got: {err_msg}"
        );
    }
}
