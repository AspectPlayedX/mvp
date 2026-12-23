//! FSRCNNX, the neural network that upscales, comes as a shader. It isn't ours to hand out, so it is got from its author
//! (https://github.com/igv/FSRCNN-TensorFlow), once, when somebody presses Download.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{settings, upload};

const LATEST: &str = "https://api.github.com/repos/igv/FSRCNN-TensorFlow/releases/latest";
const RELEASES: &str = "https://github.com/igv/FSRCNN-TensorFlow/releases/download/";
/// It has some hundred kilobytes.
const MOST: u64 = 8 * 1024 * 1024;

/// Where it is kept, whether it is there or not.
pub fn file() -> Option<PathBuf> {
    Some(settings::folder()?.join("FSRCNNX.glsl"))
}

pub fn is_here() -> bool {
    file().is_some_and(|file| file.is_file())
}

/// Blocks for a minute at most. The error is for the screen.
pub fn download() -> Result<(), String> {
    let file = file().ok_or("No Folder To Save To")?;
    get(LATEST, RELEASES, &file)
}

fn get(latest: &str, releases: &str, file: &Path) -> Result<(), String> {
    let ask = |url: &str| upload::get(url, "GitHub", Duration::from_secs(30), MOST);
    let link = asset(&ask(latest)?, releases).ok_or("Shader Not Found On GitHub")?;
    let shader = ask(&link)?;
    if !shader.contains("//!HOOK") {
        return Err("Not A Shader".into());
    }
    settings::replace(file, &shader).map_err(|_| "Can't Save Shader".into())
}

/// The link to the one for twice the size, with 16 layers, in what GitHub says about a release. From its author's own
/// releases or not at all.
fn asset(release: &str, releases: &str) -> Option<String> {
    let links = release.split("\"browser_download_url\"").skip(1).filter_map(|rest| rest.split('"').nth(1));
    links.filter(|link| link.starts_with(releases) && link.contains("_x2_16-") && link.ends_with(".glsl")).map(String::from).next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn picks_the_right_file_of_a_release() {
        let link = |name: &str| format!("{{\"name\":\"{name}\",\"browser_download_url\": \"{RELEASES}1.1/{name}\"}}");
        let release = format!("[{},{},{}]", link("checkpoints.7z"), link("FSRCNNX_x2_8-0-4-1.glsl"), link("FSRCNNX_x2_16-0-4-1.glsl"));
        assert_eq!(asset(&release, RELEASES), Some(format!("{RELEASES}1.1/FSRCNNX_x2_16-0-4-1.glsl")));
        assert_eq!(asset(&release.replace("igv/", "somebody/"), RELEASES), None);
        assert_eq!(asset("{\"message\":\"rate limited\"}", RELEASES), None);
    }

    /// Answers each request with the next of `answers`.
    fn serve(answers: impl FnOnce(&str) -> Vec<String>) -> String {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}/", server.local_addr().unwrap());
        let answers = answers(&at);
        std::thread::spawn(move || {
            for answer in answers {
                let (mut stream, _) = server.accept().unwrap();
                let _ = stream.read(&mut [0; 4096]);
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len());
            }
        });
        at
    }

    #[test]
    fn a_shader_is_kept_and_nothing_else_is() {
        let folder = std::env::temp_dir().join(format!("mvp-next-shader-{}", std::process::id()));
        let file = folder.join("FSRCNNX.glsl");
        let release = |at: &str| format!("{{\"browser_download_url\":\"{at}x/FSRCNNX_x2_16-0-4-1.glsl\"}}");
        let at = serve(|at| vec![release(at), "<html>Sign in</html>".into()]);
        assert_eq!(get(&at, &at, &file), Err("Not A Shader".into()));
        assert!(!file.exists());
        let at = serve(|at| vec![release(at), "//!HOOK LUMA\n".into()]);
        assert_eq!(get(&at, &at, &file), Ok(()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "//!HOOK LUMA\n");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
