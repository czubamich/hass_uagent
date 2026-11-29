//! Self-update from GitHub Releases, using the system `curl`.
//!
//! Every release asset must carry a minisign signature (`<asset>.minisig`)
//! made with the key whose public half is built in below. The SHA-256 file
//! only catches corrupted downloads; the signature is what stops a tampered
//! release from being installed.

use crate::platform;
use minisign_verify::{PublicKey, Signature};
use sha2::{Digest, Sha256};
use std::io;
use std::process::Command;

pub type Version = (u64, u64, u64);

/// minisign public key that release assets are signed with (release workflow
/// secret MINISIGN_KEY). Override at build time with TINYAGENT_PUBKEY.
const PUBLIC_KEY: &str = match option_env!("TINYAGENT_PUBKEY") {
    Some(k) => k,
    None => "RWSdA6DU2gBe7Um/7Ov2+5FIvDxU8w/DoRKncuOoXtd8arBH9+uDNVba",
};

pub struct Release {
    pub tag: String,
    pub version: Version,
    asset_url: String,
    sha_url: Option<String>,
    sig_url: Option<String>,
}

pub enum Outcome {
    UpToDate(String),
    Available(String),
    Updated(String),
}

pub fn parse_version(s: &str) -> Option<Version> {
    let s = s.trim().trim_start_matches('v');
    let core = s.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next().flatten().unwrap_or(0), it.next().flatten().unwrap_or(0)))
}

pub fn current() -> Version {
    parse_version(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0))
}

fn curl(args: &[&str]) -> io::Result<Vec<u8>> {
    let exe = if cfg!(windows) { "curl.exe" } else { "curl" };
    let out = Command::new(exe)
        .args(["-fsSL", "--retry", "2", "--max-time", "120", "-A", concat!("tinyagent/", env!("CARGO_PKG_VERSION"))])
        .args(args)
        .output()
        .map_err(|e| io::Error::new(e.kind(), format!("cannot run curl: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!("curl failed: {}", err.trim())));
    }
    Ok(out.stdout)
}

pub fn latest(repo: &str) -> io::Result<Release> {
    // TINYAGENT_RELEASES_URL overrides the API endpoint (used for testing).
    let url = std::env::var("TINYAGENT_RELEASES_URL")
        .unwrap_or_else(|_| format!("https://api.github.com/repos/{repo}/releases/latest"));
    let body = curl(&["-H", "Accept: application/vnd.github+json", &url])?;
    let v: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| io::Error::other(format!("bad release JSON: {e}")))?;
    let tag = v["tag_name"].as_str().unwrap_or_default().to_string();
    let version = parse_version(&tag)
        .ok_or_else(|| io::Error::other(format!("cannot parse release tag \"{tag}\"")))?;
    let name = platform::RELEASE_ASSET;
    let find = |n: &str| {
        v["assets"].as_array().and_then(|a| {
            a.iter()
                .find(|x| x["name"].as_str() == Some(n))
                .and_then(|x| x["browser_download_url"].as_str())
                .map(String::from)
        })
    };
    let asset_url = find(name)
        .ok_or_else(|| io::Error::other(format!("release {tag} has no asset {name}")))?;
    let sha_url = find(&format!("{name}.sha256"));
    let sig_url = find(&format!("{name}.minisig"));
    Ok(Release { tag, version, asset_url, sha_url, sig_url })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks the latest release and, unless `check_only`, installs it over the
/// running executable. Does not restart anything.
pub fn update(repo: &str, check_only: bool) -> io::Result<Outcome> {
    let rel = latest(repo)?;
    if rel.version <= current() {
        return Ok(Outcome::UpToDate(rel.tag));
    }
    if check_only {
        return Ok(Outcome::Available(rel.tag));
    }
    let sha_url = rel
        .sha_url
        .as_deref()
        .ok_or_else(|| io::Error::other(format!("release {} has no checksum file", rel.tag)))?;
    let expected = String::from_utf8_lossy(&curl(&[sha_url])?)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_lowercase();

    let exe = std::env::current_exe()?;
    let tmp = exe.with_file_name(".tinyagent.download");
    let _ = std::fs::remove_file(&tmp);
    // Fail early with a clear message instead of curl's "write error".
    if let Err(e) = std::fs::File::create(&tmp) {
        let who = if cfg!(windows) { "as Administrator" } else { "with sudo" };
        let dir = tmp.parent().map(|d| d.display().to_string()).unwrap_or_default();
        return Err(io::Error::new(e.kind(), format!("cannot write to {dir}: {e} (run {who})")));
    }
    curl(&["-o", &tmp.to_string_lossy(), &rel.asset_url])?;
    let data = std::fs::read(&tmp)?;
    let actual = hex(&Sha256::digest(&data));
    if actual != expected {
        let _ = std::fs::remove_file(&tmp);
        return Err(io::Error::other(format!("checksum mismatch (expected {expected}, got {actual})")));
    }
    let sig_url = rel
        .sig_url
        .as_deref()
        .ok_or_else(|| io::Error::other(format!("release {} has no signature file", rel.tag)));
    let verified = sig_url
        .and_then(|u| curl(&[u]))
        .and_then(|sig| verify_signature(&data, &String::from_utf8_lossy(&sig)));
    if let Err(e) = verified {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    platform::replace_exe(&exe, &tmp)?;
    Ok(Outcome::Updated(rel.tag))
}

fn verify_signature(data: &[u8], sig: &str) -> io::Result<()> {
    let pk = PublicKey::from_base64(PUBLIC_KEY.trim())
        .map_err(|e| io::Error::other(format!("built-in public key is invalid: {e}")))?;
    let sig = Signature::decode(sig).map_err(|e| io::Error::other(format!("bad signature file: {e}")))?;
    pk.verify(data, &sig, false)
        .map_err(|e| io::Error::other(format!("signature verification FAILED, not installing: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v0.2.1"), Some((0, 2, 1)));
        assert_eq!(parse_version("1.3"), Some((1, 3, 0)));
        assert_eq!(parse_version("v2.0.0-rc1"), Some((2, 0, 0)));
        assert_eq!(parse_version("latest"), None);
        assert!(parse_version("v0.10.0") > parse_version("v0.9.9"));
    }

    #[test]
    fn built_in_key_parses() {
        assert!(PublicKey::from_base64(PUBLIC_KEY).is_ok());
    }

    #[test]
    fn hex_digest() {
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
