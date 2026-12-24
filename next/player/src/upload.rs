//! Uploading a clip to a file host and getting a link back, all from inside the player: Catbox keeps files for good,
//! Litterbox (Catbox's sister) keeps them for up to three days. Both take anonymous uploads with a plain form post.
//! Also what is remembered of an upload, so its link can be copied again or taken down later.

use std::fs::File;
use std::io::{self, Cursor, ErrorKind, Read};
use std::path::Path;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use recoder::Canceller;
use ureq::tls::{TlsConfig, TlsProvider};
use ureq::{Agent, Error, SendBody, Timeout};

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
            Expiry::Hour => "1 Hour",
            Expiry::HalfDay => "12 Hours",
            Expiry::Day => "1 Day",
            Expiry::ThreeDays => "3 Days",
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

/// `in_all` limits everything together. An upload has no such limit, it may take an hour; there it is each step that
/// must not stall.
fn agent(in_all: Option<Duration>) -> Agent {
    let seconds = |s| Some(Duration::from_secs(s));
    Agent::config_builder()
        // Windows' own TLS: nothing extra to ship, and it trusts what the system trusts
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).build())
        .http_status_as_error(false)
        .user_agent("MVP")
        .timeout_global(in_all)
        .timeout_resolve(seconds(20))
        .timeout_connect(seconds(20))
        .timeout_per_write(seconds(60))
        // the host looks at a file before it answers
        .timeout_recv_response(seconds(180))
        .timeout_recv_body(seconds(30))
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
    let boundary = format!("----Mvp{nanos:x}");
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

/// What the thread that talks to the host has to tell.
enum News {
    /// how much of the file is gone
    Sent(f64),
    /// the link, or why there is none
    Over(Result<String, String>),
}

/// The file on its way out: tells how much has been read.
struct Outgoing {
    file: File,
    size: u64,
    sent: u64,
    news: Sender<News>,
}

impl Read for Outgoing {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.file.read(buf);
        match &read {
            Ok(n) => {
                let permille = |sent: u64| sent * 1000 / self.size.max(1);
                let before = permille(self.sent);
                self.sent += *n as u64;
                if permille(self.sent) > before {
                    let _ = self.news.send(News::Sent((self.sent as f64 / self.size as f64).min(0.999)));
                }
            }
            // said here, or it would look like the connection's fault
            Err(_) => drop(self.news.send(News::Over(Err("Can't Read File".into())))),
        }
        read
    }
}

/// Upload `path` and return its link. Blocks until done; `on_fraction` follows the bytes sent. The error is a few words
/// for the screen, "Cancelled" when cancelled, which takes effect at once, whatever the connection is doing.
pub fn upload(path: &Path, host: Host, userhash: Option<&str>, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<String, String> {
    let mut fields = vec![("reqtype", "fileupload")];
    let api = match host {
        Host::Catbox => {
            fields.extend(userhash.map(str::trim).filter(|hash| !hash.is_empty()).map(|hash| ("userhash", hash)));
            CATBOX_API
        }
        Host::Litterbox(expiry) => {
            fields.push(("time", expiry.code()));
            LITTERBOX_API
        }
    };
    upload_to(api, &fields, path, host, cancel, on_fraction)
}

fn upload_to(api: &str, fields: &[(&str, &str)], path: &Path, host: Host, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<String, String> {
    let unreadable = |e: io::Error| if e.kind() == ErrorKind::NotFound { "File Not Found" } else { "Can't Read File" };
    let file = File::open(path).map_err(unreadable)?;
    let size = file.metadata().map_err(unreadable)?.len();
    if size > host.max_bytes() {
        return Err(format!("{} Takes Up To {} MB", host.name(), host.max_bytes() >> 20));
    }
    let form = form(fields, "fileToUpload", path);
    let agent = agent(None);
    let request = agent
        .post(api)
        .header("Content-Type", format!("multipart/form-data; boundary={}", form.boundary))
        // a known length rather than chunks: not every upload server accepts chunked bodies
        .header("Content-Length", (form.head.len() as u64 + size + form.tail.len() as u64).to_string());

    // Cutting the connection ends the request, but not the search for the host nor the wait for it to pick up. So
    // that goes on without us: on its own thread, which finds the connection cut should there ever be one.
    let _cut = cancel.on_cancel(move || agent.clone().shutdown());
    let (tx, news) = channel();
    thread::spawn(move || {
        let outgoing = Outgoing { file, size, sent: 0, news: tx.clone() };
        let body = Cursor::new(form.head).chain(outgoing).chain(Cursor::new(form.tail));
        let answer = request.send(SendBody::from_owned_reader(body));
        let _ = tx.send(News::Over(answer.map_err(|e| reason(&e, host.name())).and_then(|a| link(a, host.name()))));
    });
    loop {
        match news.recv_timeout(Duration::from_millis(50)) {
            Ok(News::Sent(share)) => on_fraction(share),
            // a link that came just before the cancelling is worth more than obeying it: the clip is up
            Ok(News::Over(Err(_))) | Err(_) if cancel.is_cancelled() => return Err("Cancelled".into()),
            Ok(News::Over(result)) => return result,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("Upload Broke Off".into()),
        }
    }
}

type Response = ureq::http::Response<ureq::Body>;

/// The host answers with nothing but the link, or with a few words about what it doesn't like.
fn link(mut response: Response, host: &str) -> Result<String, String> {
    let (status, text) = read(&mut response);
    if (200..300).contains(&status) && text.starts_with("https://") && !text.contains(char::is_whitespace) {
        Ok(text)
    } else {
        Err(complaint(status, &text, host))
    }
}

fn read(response: &mut Response) -> (u16, String) {
    let text = response.body_mut().with_config().limit(64 * 1024).read_to_string().unwrap_or_default();
    (response.status().as_u16(), text.trim().to_string())
}

/// The text at an address, up to so many bytes of it. Blocks, but no longer than `patience`.
pub fn get(url: &str, host: &str, patience: Duration, most: u64) -> Result<String, String> {
    let mut response = agent(Some(patience)).get(url).call().map_err(|e| reason(&e, host))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("{host} Error {status}"));
    }
    response.body_mut().with_config().limit(most).read_to_string().map_err(|e| reason(&e, host))
}

/// The file at an address. However long it takes, as long as something comes.
pub fn fetch(url: &str, host: &str, to: &Path) -> Result<(), String> {
    let patience = Some(Duration::from_secs(30));
    let request = agent(None).get(url).config().timeout_recv_body(None).timeout_per_read(patience).build();
    let mut response = request.call().map_err(|e| reason(&e, host))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("{host} Error {status}"));
    }
    let size = response.body().content_length();
    let mut file = File::create(to).map_err(|_| "Can't Save Download")?;
    let got = io::copy(&mut response.body_mut().as_reader(), &mut file).map_err(|_| "Download Broke Off")?;
    if size.is_some_and(|size| size != got) { Err("Download Broke Off".into()) } else { Ok(()) }
}

/// "Catbox: No files given", or just the number where the answer is a whole page.
fn complaint(status: u16, text: &str, host: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim_end_matches('.');
    if line.is_empty() || line.starts_with('<') || line.chars().count() > 80 {
        format!("{host} Error {status}")
    } else {
        format!("{host}: {line}")
    }
}

/// Why there was no answer. ureq's own words are for programmers.
fn reason(error: &Error, host: &str) -> String {
    match error {
        Error::Timeout(Timeout::RecvResponse | Timeout::RecvBody | Timeout::Global) => format!("No Answer From {host}"),
        Error::Timeout(Timeout::PerWrite) => "Connection Lost".into(),
        Error::Io(e) if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof) => {
            "Connection Lost".into()
        }
        _ => format!("{host} Can't Be Reached"),
    }
}

/// Take a Catbox upload down. Only works for files uploaded with the same userhash. Blocks for half a minute at most.
pub fn delete(url: &str, userhash: &str) -> Result<(), String> {
    delete_at(CATBOX_API, url, userhash)
}

fn delete_at(api: &str, url: &str, userhash: &str) -> Result<(), String> {
    let name = url.rsplit('/').next().unwrap_or_default();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.') {
        return Err("Not A Catbox Link".into());
    }
    let hash = userhash.trim();
    if hash.is_empty() || !hash.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("Userhash Required".into());
    }
    let mut response = agent(Some(Duration::from_secs(30)))
        .post(api)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(format!("reqtype=deletefiles&userhash={hash}&files={name}"))
        .map_err(|e| reason(&e, "Catbox"))?;
    let (status, text) = read(&mut response);
    if (200..300).contains(&status) && text.to_lowercase().contains("deleted") {
        Ok(())
    } else {
        Err(complaint(status, &text, "Catbox"))
    }
}

/// An upload, to be found again later.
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

/// The list as a file, one upload per line, newest last.
pub fn history_text(list: &[Shared]) -> String {
    list.iter().map(|s| s.line() + "\n").collect()
}

pub fn parse_history(text: &str) -> Vec<Shared> {
    text.lines().filter_map(Shared::parse).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::sync::mpsc::Receiver;
    use std::thread::JoinHandle;
    use std::time::Instant;

    const LINK: &str = "https://files.catbox.moe/abc123.mp4";

    /// A clip in a folder of its own, gone at the end.
    struct Clip(PathBuf);

    impl Clip {
        fn new(name: &str, bytes: &[u8]) -> Clip {
            let folder = std::env::temp_dir().join(format!("mvp-upload-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            let clip = Clip(folder.join("Ünïcode clip.MP4"));
            std::fs::write(&clip.0, bytes).unwrap();
            clip
        }

        /// So big that no buffer on the way takes it all. The disk isn't asked for the room.
        fn big(name: &str, bytes: u64) -> Clip {
            let clip = Clip::new(name, b"");
            File::options().write(true).open(&clip.0).unwrap().set_len(bytes).unwrap();
            clip
        }
    }

    impl Drop for Clip {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    /// A host on this computer that does `serve` with whoever calls first.
    fn host<T: Send + 'static>(serve: impl FnOnce(TcpStream) -> T + Send + 'static) -> (String, JoinHandle<T>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = format!("http://{}/user/api.php", listener.local_addr().unwrap());
        (api, thread::spawn(move || serve(listener.accept().unwrap().0)))
    }

    /// Reads one whole request: what is in front of the body, and the body.
    fn request(stream: &mut TcpStream) -> (String, Vec<u8>) {
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap().to_lowercase();
        let length = head.lines().find_map(|l| l.strip_prefix("content-length: ")).expect("a known length").parse().unwrap();
        let mut body = vec![0; length];
        stream.read_exact(&mut body).unwrap();
        (head, body)
    }

    fn answer(stream: &mut TcpStream, status: &str, text: &str) {
        write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{text}", text.len()).unwrap();
    }

    fn send(api: &str, clip: &Clip, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<String, String> {
        upload_to(api, &[("reqtype", "fileupload")], &clip.0, Host::Catbox, cancel, on_fraction)
    }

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
    fn a_clip_arrives_whole_and_its_link_comes_back() {
        let bytes: Vec<u8> = (0..3_000_000_u32).map(|n| (n / 7) as u8).collect();
        let clip = Clip::new("whole", &bytes);
        let (api, server) = host(|mut stream| {
            let request = request(&mut stream);
            answer(&mut stream, "200 OK", &format!("{LINK}\n"));
            request
        });
        let mut shares = Vec::new();
        assert_eq!(send(&api, &clip, &Canceller::default(), &mut |share| shares.push(share)).unwrap(), LINK);
        let (head, body) = server.join().unwrap();
        assert!(head.starts_with("post /user/api.php http/1.1") && !head.contains("chunked"), "{head}");
        let start = body.windows(4).rposition(|w| w == b"\r\n--").unwrap() - bytes.len();
        assert!(body[start..].starts_with(&bytes) && body[..start].ends_with(b"Content-Type: video/mp4\r\n\r\n"));
        assert!(shares.len() > 10 && shares.is_sorted() && shares.iter().all(|s| (0.0..1.0).contains(s)), "{shares:?}");
    }

    /// Starts to upload, cancels once `there` says so, and returns how long it took until the upload gave up.
    fn cancelled_after(api: String, clip: Clip, there: &Receiver<()>) -> Duration {
        let cancel = Canceller::default();
        let upload = {
            let cancel = cancel.clone();
            thread::spawn(move || (send(&api, &clip, &cancel, &mut |_| {}), Instant::now()))
        };
        there.recv_timeout(Duration::from_secs(20)).unwrap();
        // whatever is about to block is given the time to
        thread::sleep(Duration::from_millis(200));
        let since = Instant::now();
        cancel.cancel();
        let (result, over) = upload.join().unwrap();
        assert_eq!(result, Err("Cancelled".into()));
        over - since
    }

    const AT_ONCE: Duration = Duration::from_millis(400);

    #[test]
    fn cancelling_does_not_wait_for_a_stalled_or_silent_host() {
        type Serve = fn(&mut TcpStream);
        let hosts: [(&str, u64, Serve); 4] = [
            ("takes nothing", 100 << 20, |_| {}),
            ("takes a little", 100 << 20, |stream| stream.read_exact(&mut [0; 100_000]).unwrap()),
            ("never answers", 1 << 20, |stream| drop(request(stream))),
            ("stops in the middle of its answer", 1 << 20, |stream| {
                request(stream);
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 35\r\n\r\nhttps://").unwrap();
            }),
        ];
        for (name, size, serve) in hosts {
            let ((tx, there), (over, given_up)) = (channel(), channel());
            let (api, server) = host(move |mut stream| {
                serve(&mut stream);
                tx.send(()).unwrap();
                given_up.recv().unwrap();
                // the line is dead before everything has come: nothing goes on behind anyone's back
                stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                let (mut rest, mut buffer, since) = (0, [0; 65_536], Instant::now());
                while let Ok(n @ 1..) = stream.read(&mut buffer) {
                    rest += n;
                }
                rest < 90 << 20 && since.elapsed() < Duration::from_secs(10)
            });
            let took = cancelled_after(api, Clip::big("silent", size), &there);
            assert!(took < AT_ONCE, "{name}: {took:?}");
            over.send(()).unwrap();
            assert!(server.join().unwrap(), "{name}");
        }
    }

    #[test]
    fn cancelling_does_not_wait_for_a_connection() {
        // one that never gets as far as shaking hands
        let (tx, there) = channel();
        let (api, server) = host(move |stream| {
            tx.send(()).unwrap();
            thread::sleep(Duration::from_millis(1500));
            drop(stream);
        });
        let took = cancelled_after(api.replace("http:", "https:"), Clip::new("shake", b"x"), &there);
        assert!(took < AT_ONCE, "{took:?}");
        server.join().unwrap();
        // and one where nobody picks up, which Windows takes two seconds to believe, and others none
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        if cfg!(windows) {
            let (tx, there) = channel();
            tx.send(()).unwrap();
            let took = cancelled_after(format!("http://{free}/"), Clip::new("nobody", b"x"), &there);
            assert!(took < AT_ONCE, "{took:?}");
        }
        // before it has begun
        let cancel = Canceller::default();
        cancel.cancel();
        assert_eq!(send(&format!("http://{free}/"), &Clip::new("early", b"x"), &cancel, &mut |_| {}), Err("Cancelled".into()));
    }

    #[test]
    fn a_link_that_came_before_the_cancelling_is_kept() {
        let (tx, answered) = channel();
        let (api, server) = host(move |mut stream| {
            request(&mut stream);
            answer(&mut stream, "200 OK", LINK);
            tx.send(()).unwrap();
        });
        let cancel = Canceller::default();
        let mut waited = false;
        let result = send(&api, &Clip::new("late", &[1; 1000]), &cancel, &mut |_| {
            if !std::mem::replace(&mut waited, true) {
                answered.recv_timeout(Duration::from_secs(20)).unwrap();
                thread::sleep(Duration::from_millis(300));
                cancel.cancel();
            }
        });
        assert_eq!(result.as_deref(), Ok(LINK));
        server.join().unwrap();
    }

    #[test]
    fn what_goes_wrong_is_said_in_a_few_words() {
        let said = [
            ("412 Precondition Failed", "No files given.\n", "Catbox: No files given"),
            ("502 Bad Gateway", "<html>\n<h1>502</h1></html>", "Catbox Error 502"),
            ("500 Internal Server Error", "", "Catbox Error 500"),
            ("200 OK", "Down for maintenance", "Catbox: Down for maintenance"),
        ];
        let clip = Clip::new("words", b"x");
        for (status, text, words) in said {
            let (api, server) = host(move |mut stream| {
                request(&mut stream);
                answer(&mut stream, status, text);
            });
            assert_eq!(send(&api, &clip, &Canceller::default(), &mut |_| {}).unwrap_err(), words);
            server.join().unwrap();
        }
        // hangs up in the middle
        let (api, server) = host(|mut stream| stream.read_exact(&mut [0; 100_000]).unwrap());
        assert_eq!(send(&api, &Clip::big("lost", 50 << 20), &Canceller::default(), &mut |_| {}).unwrap_err(), "Connection Lost");
        server.join().unwrap();
        // a port that no system gives to the servers of the other tests
        assert_eq!(send("http://127.0.0.1:1/", &clip, &Canceller::default(), &mut |_| {}).unwrap_err(), "Catbox Can't Be Reached");
        assert_eq!(reason(&Error::Timeout(Timeout::RecvResponse), "Litterbox"), "No Answer From Litterbox");
        assert_eq!(upload(Path::new("C:/nowhere/x.mp4"), Host::Catbox, None, &Canceller::default(), &mut |_| {}).unwrap_err(), "File Not Found");
    }

    #[test]
    fn too_big_is_refused_before_sending() {
        let clip = Clip::big("big", Host::Catbox.max_bytes() + 1);
        assert_eq!(upload(&clip.0, Host::Catbox, None, &Canceller::default(), &mut |_| {}).unwrap_err(), "Catbox Takes Up To 200 MB");
    }

    #[test]
    fn uploads_are_taken_down() {
        let (api, server) = host(|mut stream| {
            let (_, body) = request(&mut stream);
            answer(&mut stream, "200 OK", "Files successfully deleted.");
            String::from_utf8(body).unwrap()
        });
        assert_eq!(delete_at(&api, LINK, " abc "), Ok(()));
        assert_eq!(server.join().unwrap(), "reqtype=deletefiles&userhash=abc&files=abc123.mp4");
        let (api, server) = host(|mut stream| {
            request(&mut stream);
            answer(&mut stream, "412 Precondition Failed", "No such file");
        });
        assert_eq!(delete_at(&api, LINK, "abc"), Err("Catbox: No such file".into()));
        server.join().unwrap();
        // checked before anyone is asked
        assert_eq!(delete("https://files.catbox.moe/../../x?", "abc"), Err("Not A Catbox Link".into()));
        assert_eq!(delete(LINK, ""), Err("Userhash Required".into()));
    }

    #[test]
    fn history_round_trips() {
        let list = vec![
            Shared { at: 100, host: Host::Catbox, url: LINK.into(), name: "my\tclip.mp4".into(), size: 5 },
            Shared { at: 200, host: Host::Litterbox(Expiry::Day), url: "https://litter.catbox.moe/x1.mp4".into(), name: "b.mp4".into(), size: 9 },
        ];
        let back = parse_history(&(history_text(&list) + "junk line\n"));
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].name, "my clip.mp4");
        assert_eq!(back[1], list[1]);
        assert_eq!(back[1].expires_in(200 + 3600), Some(23 * 3600));
        assert_eq!(back[0].expires_in(1_000_000), None);
    }
}
