//! Validate local presentation inputs and own converted pages for the viewer's lifetime.
//! Native PDF rasterization stays with the platform adapters.
use crate::locale::UiLocale;
use anyhow::{Context as _, Result, bail};
use iris_base::rt::{CancelToken, Deadline};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use zip::ZipArchive;

const MAX_SOURCE_DOCUMENT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PPTX_UNCOMPRESSED_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_PPTX_ENTRIES: usize = 20_000;
const CONVERSION_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_CONVERTED_PDF_BYTES: u64 = 1024 * 1024 * 1024;

/// Only these messages cross the UI boundary. Native errors may include private paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentError {
    Source,
    Size,
    Package,
    PackageLimit,
    NoConverter,
    Conversion,
    Timeout,
    Password,
    PageCount,
    Render,
}

impl DocumentError {
    pub const fn message(self, locale: UiLocale) -> &'static str {
        match self {
            Self::Source => locale.pick(
                "无法读取文档，请检查文件和访问权限",
                "Could not read the document. Check the file and its permissions.",
            ),
            Self::Size => locale.pick(
                "文档为空或超过 512 MiB",
                "The document is empty or larger than 512 MiB.",
            ),
            Self::Package => locale.pick(
                "无法读取 PPTX，请检查文件是否完整",
                "Could not read the PPTX. Check that it is a complete presentation.",
            ),
            Self::PackageLimit => locale.pick(
                "PPTX 最多支持 20,000 个条目，解压后最多 1 GiB",
                "PPTX files are limited to 20,000 entries and 1 GiB of expanded data.",
            ),
            Self::NoConverter => locale.pick(
                "预览 PPTX 需安装 LibreOffice，或通过 IRIS_LIBREOFFICE_PATH 指定 soffice",
                "To preview PPTX, install LibreOffice or set IRIS_LIBREOFFICE_PATH to soffice.",
            ),
            Self::Conversion => locale.pick(
                "LibreOffice 未能生成可用的 PDF，输出上限为 1 GiB",
                "LibreOffice could not create a usable PDF within the 1 GiB output limit.",
            ),
            Self::Timeout => locale.pick(
                "LibreOffice 转换超过 90 秒，已停止",
                "LibreOffice conversion stopped after 90 seconds.",
            ),
            Self::Password => locale.pick(
                "暂不支持需要密码的 PDF",
                "Password-protected PDFs are not supported.",
            ),
            Self::PageCount => locale.pick(
                "PDF 页数须在 1 到 10,000 之间",
                "A PDF must contain 1 to 10,000 pages.",
            ),
            Self::Render => locale.pick(
                "无法显示此页，请检查 PDF 是否完好",
                "Could not display this page. Check the PDF file.",
            ),
        }
    }
}

impl std::fmt::Display for DocumentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message(UiLocale::En))
    }
}

impl std::error::Error for DocumentError {}

pub fn is_document_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ["pdf", "pptx"]
            .iter()
            .any(|candidate| ext.eq_ignore_ascii_case(candidate))
    }) && !path.is_dir()
}

fn find_office_converter() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("IRIS_LIBREOFFICE_PATH") {
        let path = PathBuf::from(explicit);
        if path.is_absolute() && path.is_file() {
            return Some(path);
        }
    }

    #[cfg(windows)]
    {
        for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(root) = std::env::var_os(variable) {
                for exe in ["soffice.com", "soffice.exe"] {
                    let path = PathBuf::from(&root)
                        .join("LibreOffice")
                        .join("program")
                        .join(exe);
                    if path.is_absolute() && path.is_file() {
                        return Some(path);
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let bundled = PathBuf::from("/Applications/LibreOffice.app/Contents/MacOS/soffice");
        if bundled.is_file() {
            return Some(bundled);
        }
    }

    let executable_names: &[&str] = if cfg!(windows) {
        &["soffice.com", "soffice.exe", "soffice", "libreoffice.exe"]
    } else {
        &["soffice", "libreoffice"]
    };
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .flat_map(|folder| executable_names.iter().map(move |name| folder.join(name)))
        .find(|path| path.is_absolute() && path.is_file())
}

// GPUI can exit before the background executor polls again. The cancellation
// callback must be able to reap this exact child and discard its directory now.
struct OfficeChild(Child);

impl Drop for OfficeChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn validate_pptx_archive(source: &Path) -> Result<()> {
    let file = File::open(source).context(DocumentError::Source)?;
    let mut archive = ZipArchive::new(file).context(DocumentError::Package)?;
    if archive.index_for_name("ppt/presentation.xml").is_none()
        || archive.index_for_name("[Content_Types].xml").is_none()
    {
        bail!(DocumentError::Package);
    }
    if archive.len() > MAX_PPTX_ENTRIES {
        bail!(DocumentError::PackageLimit);
    }
    let mut expanded_bytes = 0u64;
    for index in 0..archive.len() {
        let entry = archive.by_index(index).context(DocumentError::Package)?;
        expanded_bytes = expanded_bytes.saturating_add(entry.size());
        if expanded_bytes > MAX_PPTX_UNCOMPRESSED_BYTES {
            bail!(DocumentError::PackageLimit);
        }
    }
    Ok(())
}

/// Keep the isolated converter profile and PDF alive until the last page worker exits.
pub struct PreparedDocument {
    path: PathBuf,
    _temp_dir: Option<TempDir>,
}

impl PreparedDocument {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn open(source: &Path, cancel: &CancelToken) -> Result<Self> {
        if cancel.is_cancelled() {
            bail!("Presentation closed");
        }
        let metadata = std::fs::metadata(source).context(DocumentError::Source)?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SOURCE_DOCUMENT_BYTES
        {
            bail!(DocumentError::Size);
        }
        let ext = source
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        if ext.eq_ignore_ascii_case("pdf") {
            return Ok(Self {
                path: std::path::absolute(source).context(DocumentError::Source)?,
                _temp_dir: None,
            });
        }

        if !ext.eq_ignore_ascii_case("pptx") {
            bail!("Only PDF and PPTX documents are supported");
        }
        validate_pptx_archive(source)?;

        let converter = find_office_converter().context(DocumentError::NoConverter)?;
        let pending = Arc::new(Mutex::new(None));
        let slot = pending.clone();
        let _on_cancel = cancel.register_callback(Arc::new(move || {
            slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        }))?;
        // Serialize cancellation with spawn, never with the conversion or the poll delay.
        let mut slot = pending.lock().unwrap_or_else(PoisonError::into_inner);
        if cancel.is_cancelled() {
            bail!("Presentation closed");
        }
        let temp_dir = tempfile::Builder::new()
            .prefix("iris-document-")
            .tempdir()
            .context(DocumentError::Conversion)?;
        let file_stem = source
            .file_stem()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("presentation");
        let output = temp_dir.path().join(format!("{file_stem}.pdf"));
        let profile = temp_dir.path().join("lo-profile");
        let profile_url =
            url::Url::from_directory_path(&profile).map_err(|_| DocumentError::Conversion)?;

        let child = Command::new(converter)
            .arg("--headless")
            .arg(format!("-env:UserInstallation={profile_url}"))
            .arg("--convert-to")
            .arg("pdf")
            .arg("--outdir")
            .arg(temp_dir.path())
            .arg(std::path::absolute(source).context(DocumentError::Source)?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context(DocumentError::Conversion)?;

        *slot = Some((OfficeChild(child), temp_dir));
        drop(slot);

        let deadline = Instant::now() + CONVERSION_TIMEOUT;
        let temp_dir = loop {
            let mut slot = pending.lock().unwrap_or_else(PoisonError::into_inner);
            let (child, _) = slot.as_mut().context("Presentation closed")?;
            if let Some(status) = child.0.try_wait().context(DocumentError::Conversion)? {
                if !status.success() {
                    bail!(DocumentError::Conversion);
                }
                break slot.take().context("Presentation closed")?.1;
            }
            drop(slot);
            if Instant::now() >= deadline {
                bail!(DocumentError::Timeout);
            }
            cancel.sleep_until(Deadline::after(Duration::from_millis(100)))?;
        };
        let metadata = std::fs::metadata(&output).context(DocumentError::Conversion)?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_CONVERTED_PDF_BYTES {
            bail!(DocumentError::Conversion);
        }
        Ok(Self {
            path: output,
            _temp_dir: Some(temp_dir),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_size_and_cancellation_before_opening_native_pdf() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("deck.PDF");
        let cancel = CancelToken::new();
        let file = File::create(&source).unwrap();
        assert_eq!(
            PreparedDocument::open(&source, &cancel)
                .err()
                .unwrap()
                .downcast_ref::<DocumentError>(),
            Some(&DocumentError::Size)
        );
        file.set_len(10).unwrap();
        assert_eq!(
            PreparedDocument::open(&source, &cancel).unwrap().path(),
            source
        );
        cancel.cancel();
        assert!(PreparedDocument::open(&source, &cancel).is_err());
    }

    #[test]
    fn reject_non_presentation_zip_before_invoking_a_converter() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("empty.pptx");
        zip::ZipWriter::new(std::fs::File::create(&file).unwrap())
            .finish()
            .unwrap();
        assert_eq!(
            validate_pptx_archive(&file)
                .unwrap_err()
                .downcast_ref::<DocumentError>(),
            Some(&DocumentError::Package)
        );
    }

    #[test]
    fn document_extensions_are_case_insensitive_and_exclude_media() {
        let dir = tempfile::Builder::new().suffix(".pdf").tempdir().unwrap();
        assert!(!is_document_path(dir.path()));
        for path in ["lesson.pdf", "deck.Pptx"] {
            assert!(is_document_path(Path::new(path)), "{path}");
        }
        for path in [
            "movie.mp4",
            "photo.jpg",
            "song.mp3",
            "notes.txt",
            "legacy.ppt",
            "slides.odp",
        ] {
            assert!(!is_document_path(Path::new(path)), "{path}");
        }
    }
}
