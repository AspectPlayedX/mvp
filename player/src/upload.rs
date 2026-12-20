//! Uploading a clip to a file host and getting a link back, all from inside the player: Catbox keeps files for good,
//! Litterbox (Catbox's sister) keeps them for up to three days. Both take anonymous uploads with a plain form post.
//! Also remembers what was shared, so links can be copied again or taken down later.

use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use recoder::Canceller;
use ureq::tls::{TlsConfig, TlsProvider};

const CATBOX_API: &str = "https://catbox.moe/user/api.php";
const LITTERBOX_API: &str = "https://litterbox.catbox.moe/resources/internals/api.php";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expiry {
    Hour,
    HalfDay,
    Day,
    ThreeDays,
}

impl Expiry {
    pub const ALL: [Expiry; 4] = [Expiry::Hour, Expiry::HalfDay, Expiry::Day, Expiry::ThreeDays];

    /// what Litterbox's form calls it
    pub fn code(self) -> &'static str {
        match self {
            Expiry::Hour => "1h",
            Expiry::HalfDay => "12h",
            Expiry::Day => "24h",
            Expiry::ThreeDays => "72h",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Expiry::Hour => "1 hour",
            Expiry::HalfDay => "12 hours",
            Expiry::Day => "1 day",
            Expiry::ThreeDays => "3 days",
        }
    }

    pub fn seconds(self) -> u64 {
        match self {
            Expiry::Hour => 3600,
            Expiry::HalfDay => 12 * 3600,
            Expiry::Day => 24 * 3600,
            Expiry::ThreeDays => 72 * 3600,
        }
    }

    pub fn from_code(code: &str) -> Option<Expiry> {
        Expiry::ALL.into_iter().find(|e| e.code() == code)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Catbox,
    Litterbox(Expiry),
}

impl Host {
    pub fn name(self) -> &'static str {
        match self {
            Host::Catbox => "Catbox",
            Host::Litterbox(_) => "Litterbox",
        }
    }

    /// the biggest file the host takes
    pub fn max_bytes(self) -> u64 {
        match self {
            Host::Catbox => 200 * 1024 * 1024,
            Host::Litterbox(_) => 1024 * 1024 * 1024,
        }
    }
}

fn agent(send_timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder()
        // Windows' own TLS: nothing extra to ship, and it trusts what the system trusts
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).build())
        .http_status_as_error(false)
        .user_agent("Mpv-player")
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_send_body(send_timeout)
        .timeout_recv_response(Some(Duration::from_secs(180)))
        .build()
        .into()
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        _ => "application/octet-stream",
    }
}

/// The host names the file itself; only the extension of what is sent matters. Keeping the sent name plain ASCII
/// spares the form from having to encode names with accents or emoji.
fn sent_name(path: &Path) -> String {
    let ext: String = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).collect();
    if ext.is_empty() { "clip".into() } else { format!("clip.{ext}") }
}

struct Form {
    boundary: String,
    head: Vec<u8>,
    tail: Vec<u8>,
}

fn form(fields: &[(&str, &str)], file_field: &str, path: &Path) -> Form {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let boundary = format!("----MpvPlayer{nanos:x}");
    let mut head = String::new();
    for (name, value) in fields {
        head.push_str(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"));
    }
    head.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{file_field}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
        sent_name(path),
        content_type(path)
    ));
    let tail = format!("\r\n--{boundary}--\r\n").into_bytes();
    Form { boundary, head: head.into_bytes(), tail }
}

/// Counts what the upload has read of the file, and stops it when cancelled.
struct Watched<'a, R> {
    inner: R,
    sent: u64,
    total: u64,
    cancel: &'a Canceller,
    on_fraction: &'a mut dyn FnMut(f64),
}

impl<R: Read> Read for Watched<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.sent += n as u64;
        if self.total > 0 {
            (self.on_fraction)((self.sent as f64 / self.total as f64).min(0.999));
        }
        Ok(n)
    }
}

/// Upload `path` and return its link. Blocks until done; `on_fraction` follows the bytes sent.
pub fn upload(path: &Path, host: Host, userhash: Option<&str>, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|e| format!("can't read the file: {e}"))?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    if size > host.max_bytes() {
        return Err(format!("{} takes files up to {}, this one is {}", host.name(), recoder::human_size(host.max_bytes()), recoder::human_size(size)));
    }
    let (api, fields): (&str, Vec<(&str, &str)>) = match host {
        Host::Catbox => {
            let mut f = vec![("reqtype", "fileupload")];
            if let Some(hash) = userhash.filter(|h| !h.trim().is_empty()) {
                f.push(("userhash", hash.trim()));
            }
            (CATBOX_API, f)
        }
        Host::Litterbox(expiry) => (LITTERBOX_API, vec![("reqtype", "fileupload"), ("time", expiry.code())]),
    };
    let form = form(&fields, "fileToUpload", path);
    let length = form.head.len() as u64 + size + form.tail.len() as u64;
    let mut body = Cursor::new(&form.head[..])
        .chain(Watched { inner: file, sent: 0, total: size, cancel, on_fraction })
        .chain(Cursor::new(&form.tail[..]));

    let response = agent(None)
        .post(api)
        .header("Content-Type", format!("multipart/form-data; boundary={}", form.boundary))
        // a known length rather than chunks: not every upload server accepts chunked bodies
        .header("Content-Length", length.to_string())
        .send(ureq::SendBody::from_reader(&mut body));
    if cancel.is_cancelled() {
        return Err("Cancelled".into());
    }
    let mut response = response.map_err(|e| format!("couldn't reach {}: {e}", host.name()))?;
    let status = response.status().as_u16();
    let text = response.body_mut().with_config().limit(64 * 1024).read_to_string().unwrap_or_default();
    let text = text.trim();
    if (200..300).contains(&status) && text.starts_with("https://") && !text.contains(char::is_whitespace) {
        Ok(text.to_string())
    } else if text.is_empty() {
        Err(format!("{} answered with error {status}", host.name()))
    } else {
        Err(format!("{} said: {}", host.name(), text.chars().take(200).collect::<String>()))
    }
}

/// Take a Catbox upload down. Only works for files uploaded with the same userhash.
pub fn delete(url: &str, userhash: &str) -> Result<(), String> {
    let name = url.rsplit('/').next().unwrap_or_default();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.') {
        return Err(format!("that doesn't look like a Catbox link: {url}"));
    }
    let hash = userhash.trim();
    if hash.is_empty() || !hash.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("a Catbox userhash is needed to delete files".into());
    }
    let mut response = agent(Some(Duration::from_secs(30)))
        .post(CATBOX_API)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(format!("reqtype=deletefiles&userhash={hash}&files={name}"))
        .map_err(|e| format!("couldn't reach Catbox: {e}"))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    if (200..300).contains(&status) && text.to_lowercase().contains("deleted") {
        Ok(())
    } else {
        Err(format!("Catbox said: {}", text.trim().chars().take(200).collect::<String>()))
    }
}

// What was shared

#[derive(Clone, Debug, PartialEq)]
pub struct Shared {
    /// seconds since 1970
    pub at: u64,
    pub host: Host,
    pub url: String,
    /// the clip's own name, for the list
    pub name: String,
    pub size: u64,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Shared {
    /// seconds until a Litterbox upload is gone; None for ones that last
    pub fn expires_in(&self, now: u64) -> Option<i64> {
        match self.host {
            Host::Catbox => None,
            Host::Litterbox(e) => Some((self.at + e.seconds()) as i64 - now as i64),
        }
    }

    fn line(&self) -> String {
        let host = match self.host {
            Host::Catbox => "catbox".to_string(),
            Host::Litterbox(e) => format!("litterbox:{}", e.code()),
        };
        let name = self.name.replace(['\t', '\n', '\r'], " ");
        format!("{}\t{host}\t{}\t{}\t{name}", self.at, self.size, self.url)
    }

    fn parse(line: &str) -> Option<Shared> {
        let mut p = line.splitn(5, '\t');
        let at = p.next()?.parse().ok()?;
        let host = match p.next()? {
            "catbox" => Host::Catbox,
            other => Host::Litterbox(Expiry::from_code(other.strip_prefix("litterbox:")?)?),
        };
        let size = p.next()?.parse().ok()?;
        let url = p.next()?.to_string();
        let name = p.next().unwrap_or_default().to_string();
        url.starts_with("https://").then_some(Shared { at, host, url, name, size })
    }
}

fn history_file() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("Mpv").join("shared.txt"))
}

pub fn parse_history(text: &str) -> Vec<Shared> {
    text.lines().filter_map(Shared::parse).collect()
}

pub fn history_text(list: &[Shared]) -> String {
    list.iter().map(|s| s.line() + "\n").collect()
}

/// Newest last, as written.
pub fn load_history() -> Vec<Shared> {
    history_file().and_then(|f| fs::read_to_string(f).ok()).map(|t| parse_history(&t)).unwrap_or_default()
}

pub fn save_history(list: &[Shared]) {
    if let Some(path) = history_file() {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(path, history_text(list));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_layout() {
        let f = form(&[("reqtype", "fileupload"), ("time", "24h")], "fileToUpload", Path::new("C:/v/Ünïcode clip.MP4"));
        let head = String::from_utf8(f.head).unwrap();
        assert!(head.starts_with(&format!("--{}\r\nContent-Disposition: form-data; name=\"reqtype\"\r\n\r\nfileupload\r\n", f.boundary)));
        assert!(head.contains("name=\"time\"\r\n\r\n24h\r\n"));
        assert!(head.ends_with("name=\"fileToUpload\"; filename=\"clip.mp4\"\r\nContent-Type: video/mp4\r\n\r\n"), "{head}");
        assert_eq!(String::from_utf8(f.tail).unwrap(), format!("\r\n--{}--\r\n", f.boundary));
    }

    #[test]
    fn history_round_trips() {
        let list = vec![
            Shared { at: 100, host: Host::Catbox, url: "https://files.catbox.moe/abc123.mp4".into(), name: "my\tclip.mp4".into(), size: 5 },
            Shared { at: 200, host: Host::Litterbox(Expiry::Day), url: "https://litter.catbox.moe/x1.mp4".into(), name: "b.mp4".into(), size: 9 },
        ];
        let back = parse_history(&(history_text(&list) + "junk line\n"));
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].name, "my clip.mp4");
        assert_eq!(back[1], list[1]);
        assert_eq!(back[1].expires_in(200 + 3600), Some(23 * 3600));
        assert_eq!(back[0].expires_in(1_000_000), None);
    }

    #[test]
    fn deleting_checks_its_input() {
        assert!(delete("https://files.catbox.moe/../../x", "abc").is_err());
        assert!(delete("https://files.catbox.moe/abc.mp4", "").is_err());
    }

    #[test]
    fn too_big_is_refused_before_sending() {
        let dir = std::env::temp_dir().join(format!("mpv-upload-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("big.mp4");
        let f = fs::File::create(&file).unwrap();
        f.set_len(Host::Catbox.max_bytes() + 1).unwrap();
        drop(f);
        let err = upload(&file, Host::Catbox, None, &Canceller::default(), &mut |_| {}).unwrap_err();
        assert!(err.contains("up to"), "{err}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
