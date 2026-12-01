//! Blocking I/O helpers used by the runtime (never by `App`): clipboard access, reading local
//! files for attachment, image decoding.

use anyhow::{Context, anyhow};
use std::path::{Path, PathBuf};

/// What the system clipboard holds, in the order we prefer it.
#[derive(Debug)]
pub enum ClipboardContent {
    /// PNG-encoded image.
    Image { png: Vec<u8>, width: u32, height: u32 },
    /// Files copied in a file manager.
    Files(Vec<PathBuf>),
    Text(String),
    Empty,
}

pub fn encode_png(rgba: image::RgbaImage) -> anyhow::Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(rgba).write_to(&mut out, image::ImageFormat::Png).context("PNG encoding failed")?;
    Ok(out.into_inner())
}

/// Reads the clipboard: copied files first, then an image (PNG-encoded), then text.
pub fn read_clipboard() -> anyhow::Result<ClipboardContent> {
    let mut cb = arboard::Clipboard::new().map_err(|e| anyhow!("clipboard unavailable: {e}"))?;
    if let Ok(files) = cb.get().file_list()
        && !files.is_empty()
    {
        return Ok(ClipboardContent::Files(files));
    }
    match cb.get_image() {
        Ok(img) => {
            let (w, h) = (img.width as u32, img.height as u32);
            let rgba = image::RgbaImage::from_raw(w, h, img.bytes.into_owned())
                .ok_or_else(|| anyhow!("clipboard image has an unexpected size"))?;
            return Ok(ClipboardContent::Image { png: encode_png(rgba)?, width: w, height: h });
        }
        Err(arboard::Error::ContentNotAvailable) => {}
        Err(e) => tracing::debug!("clipboard image read failed: {e}"),
    }
    match cb.get_text() {
        Ok(t) if !t.is_empty() => Ok(ClipboardContent::Text(t)),
        _ => Ok(ClipboardContent::Empty),
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Resolves `~/x`, relative paths (against `cwd`) and `file://` leftovers.
pub fn resolve_path(path: &str, cwd: &str) -> PathBuf {
    let p = path.trim().trim_matches('"');
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\"))
        && let Some(home) = home_dir()
    {
        return home.join(rest);
    }
    let pb = PathBuf::from(p);
    if pb.is_absolute() { pb } else { Path::new(cwd).join(pb) }
}

/// Mime type from the content when recognizable, else from the extension; text files that
/// carry an unknown extension become `text/plain`.
pub fn sniff_mime(path: &Path, bytes: &[u8]) -> String {
    if let Ok(fmt) = image::guess_format(bytes) {
        let m = match fmt {
            image::ImageFormat::Png => Some("image/png"),
            image::ImageFormat::Jpeg => Some("image/jpeg"),
            image::ImageFormat::Gif => Some("image/gif"),
            image::ImageFormat::WebP => Some("image/webp"),
            image::ImageFormat::Bmp => Some("image/bmp"),
            _ => None,
        };
        if let Some(m) = m {
            return m.to_owned();
        }
    }
    let head = &bytes[..bytes.len().min(8192)];
    let looks_text = !head.contains(&0)
        && match std::str::from_utf8(head) {
            Ok(_) => true,
            // A multi-byte char cut at the sniff boundary is still text.
            Err(e) => e.error_len().is_none(),
        };
    let guess = mime_guess::from_path(path).first();
    if looks_text {
        match guess {
            Some(m)
                if m.type_() == mime_guess::mime::TEXT
                    || matches!(m.subtype().as_str(), "json" | "xml" | "javascript" | "toml" | "yaml" | "x-sh") =>
            {
                m.essence_str().to_owned()
            }
            _ => "text/plain".to_owned(),
        }
    } else {
        guess.map(|m| m.essence_str().to_owned()).unwrap_or_else(|| "application/octet-stream".to_owned())
    }
}

pub struct LocalFile {
    pub path: PathBuf,
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// Reads a file for upload with friendly errors.
pub fn read_local_file(path: &str, cwd: &str, max_bytes: u64) -> Result<LocalFile, String> {
    let resolved = resolve_path(path, cwd);
    let meta = std::fs::metadata(&resolved).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "no such file".to_owned(),
        std::io::ErrorKind::PermissionDenied => "permission denied".to_owned(),
        _ => e.to_string(),
    })?;
    if meta.is_dir() {
        return Err("is a directory".into());
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "too large ({} > {})",
            crate::status::fmt_bytes(meta.len()),
            crate::status::fmt_bytes(max_bytes)
        ));
    }
    let bytes = std::fs::read(&resolved).map_err(|e| e.to_string())?;
    let name = resolved.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let mime = sniff_mime(&resolved, &bytes);
    Ok(LocalFile { path: resolved, name, mime, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_and_home_paths() {
        let cwd = if cfg!(windows) { r"C:\work" } else { "/work" };
        assert_eq!(resolve_path("src/main.rs", cwd), Path::new(cwd).join("src/main.rs"));
        let abs = if cfg!(windows) { r"D:\x\y.png" } else { "/x/y.png" };
        assert_eq!(resolve_path(abs, cwd), PathBuf::from(abs));
        assert_eq!(resolve_path(&format!("\"{abs}\""), cwd), PathBuf::from(abs));
        if let Some(home) = home_dir() {
            assert_eq!(resolve_path("~/notes.md", cwd), home.join("notes.md"));
        }
    }

    #[test]
    fn reads_files_with_spaces_and_sniffs_mime() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("My Files");
        std::fs::create_dir_all(&sub).unwrap();
        let txt = sub.join("notes file.unknownext");
        std::fs::write(&txt, "hello world").unwrap();
        let f = read_local_file(txt.to_str().unwrap(), "/", 1024).unwrap();
        assert_eq!(f.name, "notes file.unknownext");
        assert_eq!(f.mime, "text/plain");

        let png = sub.join("pic.dat");
        let img = image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 255]));
        std::fs::write(&png, encode_png(img).unwrap()).unwrap();
        let f = read_local_file(png.to_str().unwrap(), "/", 1 << 20).unwrap();
        assert_eq!(f.mime, "image/png");

        let rs = sub.join("main.rs");
        std::fs::write(&rs, "fn main() {}").unwrap();
        assert!(read_local_file(rs.to_str().unwrap(), "/", 1024).unwrap().mime.starts_with("text/"));

        assert_eq!(read_local_file(sub.to_str().unwrap(), "/", 1024).err().unwrap(), "is a directory");
        assert_eq!(read_local_file(sub.join("nope").to_str().unwrap(), "/", 1024).err().unwrap(), "no such file");
        assert!(read_local_file(txt.to_str().unwrap(), "/", 3).err().unwrap().starts_with("too large"));
        let rel = read_local_file("notes file.unknownext", sub.to_str().unwrap(), 1024).unwrap();
        assert_eq!(rel.bytes, b"hello world");
    }

    #[test]
    fn binary_is_not_text() {
        let m = sniff_mime(Path::new("blob.bin"), &[0, 159, 146, 150, 0, 1]);
        assert_eq!(m, "application/octet-stream");
    }
}
