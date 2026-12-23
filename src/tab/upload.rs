//! File uploads from bytes in memory, like Playwright's `set_input_files` with a
//! `{name, mimeType, buffer}` payload.
//!
//! How the bytes reach the page: the files are built in the page (`new File([...], name,
//! {type})`) and handed to the input through a `DataTransfer`, the way a drop or a paste gives
//! a page files, then `input` and `change` fire as if a person picked them. This was chosen
//! over writing the bytes to a temporary folder and passing paths to `DOM.setFileInputFiles`
//! because:
//!
//! - the MIME type is exactly the one given (a path upload gets the type the browser guesses
//!   from the extension, so a test of "the server rejects a PDF labelled as an image" is not
//!   possible with paths);
//! - nothing touches the disk: test files holding (synthetic) patient data leave no copies in
//!   `%TEMP%` for a cleanup job or a virus scanner to find;
//! - a file chosen through a path is read by the browser lazily, when the page reads it or the
//!   form is sent, so a temporary copy could not be deleted after the call: it would have to
//!   live as long as the page might read it.
//!
//! Very large payloads (over [`INLINE_LIMIT`] in total) would make one huge DevTools message,
//! so they are written to a private temporary folder (one per tab, removed when the tab is
//! dropped) and uploaded by path; their MIME type is then the browser's guess.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use base64::Engine;
use chromiumoxide::cdp::js_protocol::runtime::{
    CallArgument, CallFunctionOnParams, EvaluateParams, RemoteObjectId,
};

use super::Tab;

/// Largest total payload handed to the page in memory; above it files go through a private
/// temporary folder.
pub const INLINE_LIMIT: usize = 32 * 1024 * 1024;

/// A file made in memory, like Playwright's `FilePayload`.
#[derive(Clone, PartialEq, Eq)]
pub struct FilePayload {
    /// the file name the page sees (no folders)
    pub name: String,
    /// e.g. `text/csv`; empty lets the page see no type
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for FilePayload {
    // the bytes may be (synthetic) patient data: never print them
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilePayload")
            .field("name", &self.name)
            .field("mime_type", &self.mime_type)
            .field("bytes", &format_args!("{} bytes", self.bytes.len()))
            .finish()
    }
}

impl FilePayload {
    pub fn new(
        name: impl Into<String>,
        mime_type: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> Self {
        Self {
            name: name.into(),
            mime_type: mime_type.into(),
            bytes: bytes.into(),
        }
    }

    /// Read a file from disk, with a MIME type from its extension.
    pub fn from_path(path: &Path) -> Result<Self> {
        let bytes =
            std::fs::read(path).map_err(|e| anyhow!("can't upload {}: {e}", path.display()))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Self {
            mime_type: mime_for(&name).to_string(),
            name,
            bytes,
        })
    }
}

/// One file for [`Tab::set_input_files_from`]: a path on disk or bytes in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputFile {
    Path(PathBuf),
    Payload(FilePayload),
}

impl From<PathBuf> for InputFile {
    fn from(p: PathBuf) -> Self {
        InputFile::Path(p)
    }
}
impl From<&Path> for InputFile {
    fn from(p: &Path) -> Self {
        InputFile::Path(p.to_path_buf())
    }
}
impl From<FilePayload> for InputFile {
    fn from(p: FilePayload) -> Self {
        InputFile::Payload(p)
    }
}

/// A MIME type for a file name, from its extension (`application/octet-stream` when unknown).
pub fn mime_for(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "htm" | "html" => "text/html",
        "json" => "application/json",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        "dcm" => "application/dicom",
        "hl7" => "x-application/hl7-v2+er7",
        "zip" => "application/zip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "rtf" => "application/rtf",
        _ => "application/octet-stream",
    }
}

/// Only a plain file name is allowed: no folders, nothing a path could be built from.
fn check_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':', '\0'])
        || name.chars().any(char::is_control)
    {
        bail!("upload file name `{name}` must be a plain file name (no folders)");
    }
    Ok(())
}

/// The page-side function: build the files and give them to the input.
const ASSIGN_JS: &str = r#"function (files) {
  const dt = new DataTransfer();
  for (const f of files) {
    const bin = atob(f.b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    dt.items.add(new File([bytes], f.name, { type: f.type, lastModified: f.lastModified }));
  }
  this.files = dt.files;
  this.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
  this.dispatchEvent(new Event('change', { bubbles: true }));
  return this.files.length;
}"#;

impl Tab {
    /// `set_input_files` with files made in memory (Playwright's `FilePayload`): the page gets
    /// files with exactly these names, MIME types and bytes, then `input` and `change` events.
    /// See the module docs for how; an empty list clears the input.
    ///
    /// ```no_run
    /// # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
    /// use pneumatic::FilePayload;
    /// tab.set_input_file_payloads("#upload", &[FilePayload::new(
    ///     "results.csv",
    ///     "text/csv",
    ///     "mrn,value\nTEST-1,4.2\n",
    /// )])
    /// .await?;
    /// # Ok(()) }
    /// ```
    pub async fn set_input_file_payloads(
        &self,
        selector: &str,
        files: &[FilePayload],
    ) -> Result<()> {
        let all: Vec<InputFile> = files.iter().cloned().map(InputFile::Payload).collect();
        self.set_input_files_from(selector, &all).await
    }

    /// `set_input_files` with any mix of paths and in-memory files. Only paths: the browser
    /// reads the files itself, as [`Tab::set_input_files`]. Any in-memory file: paths are read
    /// here and everything goes over in memory (MIME types of paths from their extension).
    pub async fn set_input_files_from(&self, selector: &str, files: &[InputFile]) -> Result<()> {
        if files.iter().all(|f| matches!(f, InputFile::Path(_))) {
            let paths: Vec<PathBuf> = files
                .iter()
                .filter_map(|f| match f {
                    InputFile::Path(p) => Some(p.clone()),
                    InputFile::Payload(_) => None,
                })
                .collect();
            return self.set_input_files(selector, &paths).await;
        }
        let mut payloads = Vec::with_capacity(files.len());
        for f in files {
            payloads.push(match f {
                InputFile::Path(p) => FilePayload::from_path(p)?,
                InputFile::Payload(p) => {
                    check_name(&p.name)?;
                    p.clone()
                }
            });
        }
        let names = payloads
            .iter()
            .map(|p| p.name.clone())
            .collect::<Vec<_>>()
            .join(", ");
        let total: usize = payloads.iter().map(|p| p.bytes.len()).sum();
        if total > INLINE_LIMIT {
            let paths = self.write_upload_files(&payloads)?;
            return self.set_input_files(selector, &paths).await;
        }
        let n = payloads.len();
        self.traced("set_input_files", selector, &names, async move {
            self.wait_internal(selector, "attached", false).await?;
            let id = self.file_input(selector, n).await?;
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let arg: Vec<serde_json::Value> = payloads
                .iter()
                .map(|p| {
                    serde_json::json!({
                        "name": p.name,
                        "type": p.mime_type,
                        "lastModified": now_ms,
                        "b64": base64::engine::general_purpose::STANDARD.encode(&p.bytes),
                    })
                })
                .collect();
            let call = CallFunctionOnParams::builder()
                .function_declaration(ASSIGN_JS)
                .object_id(id)
                .argument(
                    CallArgument::builder()
                        .value(serde_json::Value::Array(arg))
                        .build(),
                )
                .return_by_value(true)
                .build()
                .map_err(|e| anyhow!(e))?;
            let r = self.page.execute(call).await?.result;
            if let Some(ex) = r.exception_details {
                let msg = ex.exception.and_then(|e| e.description).unwrap_or(ex.text);
                bail!("set_input_files {selector}: {msg}");
            }
            Ok(())
        })
        .await
    }

    /// The file input `selector` matches, checked to take `n` files.
    async fn file_input(&self, selector: &str, n: usize) -> Result<RemoteObjectId> {
        let sel = serde_json::to_string(selector)?;
        let expr = format!(
            "(() => {{ const e = window.__pneumatic.first({sel}); \
             if (!e) throw new Error('no element matches the selector'); \
             if (!(e.tagName === 'INPUT' && (e.type || '').toLowerCase() === 'file')) \
             throw new Error('not a file input: <' + e.tagName.toLowerCase() + '>'); \
             if (!e.multiple && {n} > 1) throw new Error('this input takes one file'); \
             return e; }})()"
        );
        let params = EvaluateParams::builder()
            .expression(expr)
            .return_by_value(false)
            .build()
            .map_err(|e| anyhow!(e))?;
        let r = self.page.execute(params).await?.result;
        if let Some(ex) = r.exception_details {
            let msg = ex.exception.and_then(|e| e.description).unwrap_or(ex.text);
            bail!("set_input_files {selector}: {msg}");
        }
        r.result
            .object_id
            .ok_or_else(|| anyhow!("set_input_files {selector}: no element"))
    }

    /// Write payloads to this tab's private upload folder (each call in its own sub-folder, so
    /// the files keep their names). Removed when the tab is dropped.
    fn write_upload_files(&self, payloads: &[FilePayload]) -> Result<Vec<PathBuf>> {
        let base = {
            let mut g = self.addons.upload_dir.lock().unwrap();
            match &*g {
                Some(d) => d.clone(),
                None => {
                    let d = std::env::temp_dir().join(format!(
                        "pneumatic-upload-{}-{:x}",
                        std::process::id(),
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or(0)
                    ));
                    std::fs::create_dir_all(&d)?;
                    *g = Some(d.clone());
                    d
                }
            }
        };
        let n = std::fs::read_dir(&base).map(|r| r.count()).unwrap_or(0);
        let dir = base.join(n.to_string());
        std::fs::create_dir_all(&dir)?;
        let mut out = Vec::new();
        for p in payloads {
            let path = dir.join(&p.name);
            std::fs::write(&path, &p.bytes)
                .map_err(|e| anyhow!("writing upload {}: {e}", path.display()))?;
            out.push(path);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_must_be_plain() {
        assert!(check_name("results.csv").is_ok());
        assert!(check_name("résumé 2026.pdf").is_ok());
        for bad in ["", "..", "a/b.txt", "..\\x", "c:x", "a\nb"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn mime_from_extension() {
        assert_eq!(mime_for("a.CSV"), "text/csv");
        assert_eq!(mime_for("scan.pdf"), "application/pdf");
        assert_eq!(mime_for("noext"), "application/octet-stream");
    }

    #[test]
    fn debug_hides_the_bytes() {
        let p = FilePayload::new("a.txt", "text/plain", "123-45-6789");
        let d = format!("{p:?}");
        assert!(d.contains("11 bytes") && !d.contains("6789"), "{d}");
    }

    #[test]
    fn from_path_reads_and_guesses_the_type() {
        let d = std::env::temp_dir().join(format!("pneumatic-upload-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("x.json");
        std::fs::write(&f, b"{}").unwrap();
        let p = FilePayload::from_path(&f).unwrap();
        assert_eq!(
            (p.name.as_str(), p.mime_type.as_str(), p.bytes.as_slice()),
            ("x.json", "application/json", &b"{}"[..])
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
