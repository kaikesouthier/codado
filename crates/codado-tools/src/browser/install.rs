//! Downloading Chrome for Testing into codado's data directory, for machines without a Chromium
//! browser (Settings › Browser › Download; the agent never does this by itself).
//!
//! The current stable build's address comes from Google's own index; the zip is unpacked by a
//! small reader of its own (stored and deflated entries, CRC-checked, no paths outside the
//! folder), so no unzip program is needed.

use super::launch;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

const INDEX: &str = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";

/// Called with (bytes so far, total bytes or 0) while the zip downloads.
#[derive(Clone)]
pub struct InstallProgress(pub Arc<dyn Fn(u64, u64) + Send + Sync>);

/// Whether Chrome for Testing has a build for this system.
pub fn can_install() -> bool {
    platform().is_some()
}

fn platform() -> Option<&'static str> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some("win64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux64")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("mac-arm64")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("mac-x64")
    } else {
        None
    }
}

/// Downloads and unpacks the current stable Chrome for Testing; returns it as found.
pub async fn install_chrome_for_testing(data_dir: &Path, progress: Option<InstallProgress>) -> Result<launch::Found, String> {
    let platform = platform().ok_or("Chrome for Testing has no build for this system")?;
    let client = reqwest::Client::builder().build().map_err(|e| e.to_string())?;
    let index: Value = client.get(INDEX).send().await.and_then(reqwest::Response::error_for_status).map_err(|e| format!("could not read the Chrome for Testing index: {e}"))?.json().await.map_err(|e| e.to_string())?;
    let stable = index.get("channels").and_then(|c| c.get("Stable")).ok_or("the index has no stable channel")?;
    let version = stable.get("version").and_then(Value::as_str).unwrap_or("?").to_owned();
    let url = stable
        .get("downloads")
        .and_then(|d| d.get("chrome"))
        .and_then(Value::as_array)
        .and_then(|list| list.iter().find(|e| e.get("platform").and_then(Value::as_str) == Some(platform)))
        .and_then(|e| e.get("url").and_then(Value::as_str))
        .ok_or_else(|| format!("the index has no {platform} download"))?
        .to_owned();
    if !url.starts_with("https://storage.googleapis.com/") {
        return Err(format!("unexpected download address {url}"));
    }
    let dir = data_dir.join("browser");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let part = dir.join("chrome-download.zip.part");
    let mut resp = client.get(&url).send().await.and_then(reqwest::Response::error_for_status).map_err(|e| format!("could not download Chrome for Testing: {e}"))?;
    let total = resp.content_length().unwrap_or(0);
    {
        let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut done = 0u64;
        while let Some(chunk) = resp.chunk().await.map_err(|e| format!("the download broke off: {e}"))? {
            file.write_all(&chunk).map_err(|e| e.to_string())?;
            done += chunk.len() as u64;
            if let Some(p) = &progress {
                (p.0)(done, total);
            }
        }
        file.flush().map_err(|e| e.to_string())?;
    }
    let staging = dir.join("chrome.new");
    let _ = std::fs::remove_dir_all(&staging);
    let (p, s) = (part.clone(), staging.clone());
    tokio::task::spawn_blocking(move || unzip(&p, &s)).await.map_err(|e| e.to_string())??;
    let _ = std::fs::remove_file(&part);
    let target = launch::downloaded_dir(data_dir);
    let _ = std::fs::remove_dir_all(&target);
    std::fs::rename(&staging, &target).map_err(|e| format!("could not put Chrome for Testing in place: {e}"))?;
    let exe = launch::downloaded_exe(data_dir);
    if !exe.is_file() {
        return Err(format!("the download did not contain {}", exe.display()));
    }
    tracing::info!(version, "installed Chrome for Testing");
    Ok(launch::Found { name: "Chrome for Testing".into(), path: exe, source: "codado" })
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

struct Entry {
    name: String,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    offset: u64,
    unix_mode: Option<u32>,
}

/// Unpacks the zip at `zip` into `to` (created).
pub(crate) fn unzip(zip: &Path, to: &Path) -> Result<(), String> {
    let mut f = std::fs::File::open(zip).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let tail_len = len.min(65_557);
    f.seek(SeekFrom::Start(len - tail_len)).map_err(|e| e.to_string())?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).map_err(|e| e.to_string())?;
    let eocd = (0..tail.len().saturating_sub(21)).rev().find(|&i| u32_at(&tail, i) == 0x0605_4b50).ok_or("not a zip file")?;
    let count = u16_at(&tail, eocd + 10) as usize;
    let cd_size = u32_at(&tail, eocd + 12);
    let cd_offset = u32_at(&tail, eocd + 16);
    if cd_size == u32::MAX || cd_offset == u32::MAX || count == 0xFFFF {
        return Err("the zip is too large for codado's unpacker (zip64)".into());
    }
    f.seek(SeekFrom::Start(u64::from(cd_offset))).map_err(|e| e.to_string())?;
    let mut cd = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd).map_err(|e| e.to_string())?;
    let mut entries = Vec::with_capacity(count);
    let mut i = 0;
    for _ in 0..count {
        if i + 46 > cd.len() || u32_at(&cd, i) != 0x0201_4b50 {
            return Err("the zip's directory is damaged".into());
        }
        let made_by = u16_at(&cd, i + 4);
        let method = u16_at(&cd, i + 10);
        let crc = u32_at(&cd, i + 16);
        let compressed = u32_at(&cd, i + 20);
        let size = u32_at(&cd, i + 24);
        let (n, e, c) = (u16_at(&cd, i + 28) as usize, u16_at(&cd, i + 30) as usize, u16_at(&cd, i + 32) as usize);
        let ext = u32_at(&cd, i + 38);
        let offset = u32_at(&cd, i + 42);
        let name = String::from_utf8_lossy(&cd[i + 46..i + 46 + n]).into_owned();
        entries.push(Entry {
            name,
            method,
            crc,
            compressed: u64::from(compressed),
            size: u64::from(size),
            offset: u64::from(offset),
            unix_mode: (made_by >> 8 == 3).then_some(ext >> 16),
        });
        i += 46 + n + e + c;
    }
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for entry in entries {
        let rel = PathBuf::from(entry.name.replace('\\', "/"));
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(format!("the zip has an unsafe path: {}", entry.name));
        }
        let out = to.join(&rel);
        if entry.name.ends_with('/') {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut local = [0u8; 30];
        f.seek(SeekFrom::Start(entry.offset)).map_err(|e| e.to_string())?;
        f.read_exact(&mut local).map_err(|e| e.to_string())?;
        if u32_at(&local, 0) != 0x0403_4b50 {
            return Err("the zip is damaged".into());
        }
        let skip = 30 + u64::from(u16_at(&local, 26)) + u64::from(u16_at(&local, 28));
        f.seek(SeekFrom::Start(entry.offset + skip)).map_err(|e| e.to_string())?;
        let raw = (&mut f).take(entry.compressed);
        let mut reader: Box<dyn Read> = match entry.method {
            0 => Box::new(raw),
            8 => Box::new(flate2::read::DeflateDecoder::new(raw)),
            m => return Err(format!("the zip uses compression method {m}, which codado cannot unpack")),
        };
        let mut file = std::fs::File::create(&out).map_err(|e| e.to_string())?;
        let mut crc = flate2::Crc::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut written = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| format!("could not unpack {}: {e}", entry.name))?;
            if n == 0 {
                break;
            }
            crc.update(&buf[..n]);
            file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            written += n as u64;
        }
        if crc.sum() != entry.crc || written != entry.size {
            return Err(format!("{} did not unpack correctly (the download may be damaged)", entry.name));
        }
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode.filter(|m| *m & 0o777 != 0) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode & 0o755));
        }
        #[cfg(not(unix))]
        let _ = entry.unix_mode;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A zip with one stored and one deflated file, written by hand.
    fn make_zip(path: &Path, files: &[(&str, &[u8], bool)]) {
        use flate2::write::DeflateEncoder;
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, data, deflate) in files {
            let mut crc = flate2::Crc::new();
            crc.update(data);
            let body = if *deflate {
                let mut e = DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let offset = out.len() as u32;
            let method: u16 = if *deflate { 8 } else { 0 };
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0]);
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&[0; 4]);
            out.extend_from_slice(&crc.sum().to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&body);
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&(0x0314u16).to_le_bytes());
            cd.extend_from_slice(&[20, 0, 0, 0]);
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&[0; 4]);
            cd.extend_from_slice(&crc.sum().to_le_bytes());
            cd.extend_from_slice(&(body.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&[0; 8]);
            cd.extend_from_slice(&((0o100755u32) << 16).to_le_bytes());
            cd.extend_from_slice(&offset.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&[0; 2]);
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn unpacks_stored_and_deflated_entries_and_refuses_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("a.zip");
        let big = b"chrome ".repeat(5000);
        make_zip(&zip, &[("chrome-x/chrome", &big, true), ("chrome-x/README", b"hello", false)]);
        let to = dir.path().join("out");
        unzip(&zip, &to).unwrap();
        assert_eq!(std::fs::read(to.join("chrome-x/chrome")).unwrap(), big);
        assert_eq!(std::fs::read(to.join("chrome-x/README")).unwrap(), b"hello");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(to.join("chrome-x/chrome")).unwrap().permissions().mode() & 0o111, 0o111);
        }
        make_zip(&zip, &[("../evil", b"x", false)]);
        assert!(unzip(&zip, &dir.path().join("out2")).unwrap_err().contains("unsafe path"));
        assert!(!dir.path().join("evil").exists());
    }
}
