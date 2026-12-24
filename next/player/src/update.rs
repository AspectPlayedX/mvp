//! A newer version, from the player's own releases on GitHub: looked for at every start, and put in the place of this one when
//! somebody presses Update. How that is done differs from system to system, see `shell`.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crate::{shell, upload};

const LATEST: &str = "https://api.github.com/repos/AspectPlayedX/mvp/releases/latest";
const RELEASES: &str = "https://github.com/AspectPlayedX/mvp/releases/download/";

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub version: String,
    link: String,
}

/// None as well when GitHub can't be reached: there is another start. Nor is a player looked after that wasn't installed.
pub fn look() -> Option<Update> {
    if cfg!(feature = "robot") {
        return None;
    }
    shell::installed()?;
    let release = upload::get(LATEST, "GitHub", Duration::from_secs(30), 8 * 1024 * 1024).ok()?;
    newer(&release, env!("CARGO_PKG_VERSION"))
}

/// Blocks until it is there. Returns what to start then.
pub fn install(update: &Update) -> Result<PathBuf, String> {
    let at = shell::installed().ok_or("MVP Isn't Installed")?;
    let folder = std::env::temp_dir().join(format!("mvp-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    // it has to be a new one: others may write to the folder for temporary files too
    fs::create_dir(&folder).map_err(|e| shell::why(&e))?;
    let file = folder.join(shell::DOWNLOAD);
    let done = upload::fetch(&update.link, "GitHub", &file).and_then(|()| shell::install(&file, &at));
    let _ = fs::remove_dir_all(&folder);
    done.map(|()| at)
}

/// What GitHub says about a release, if it is newer than `than` and has a file for this system. From our own releases or not at all.
fn newer(release: &str, than: &str) -> Option<Update> {
    let texts = |name: &str| release.split(&format!("\"{name}\"")).skip(1).filter_map(|rest| rest.split('"').nth(1)).collect::<Vec<_>>();
    let version = texts("tag_name").first()?.trim_start_matches('v').to_owned();
    if numbers(&version)? <= numbers(than)? {
        return None;
    }
    let ours = |link: &&str| link.starts_with(RELEASES) && link.to_ascii_lowercase().ends_with(shell::DOWNLOAD);
    let link = texts("browser_download_url").into_iter().find(ours)?.to_owned();
    Some(Update { version, link })
}

fn numbers(version: &str) -> Option<Vec<u32>> {
    version.split('.').map(|n| n.parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, at: &str) -> String {
        let names = ["linux-x86_64.tar.gz", "macOS-arm64.dmg", "MVP-Setup.exe"];
        let files = names.map(|name| format!("{{\"name\":\"{name}\",\"browser_download_url\":\"{at}{tag}/{name}\"}}"));
        format!("{{\"tag_name\":\"{tag}\",\"assets\":[{}],\"body\":\"\\\"tag_name\\\": \\\"9.9.9\\\"\"}}", files.join(","))
    }

    #[test]
    fn only_a_newer_version_is_an_update() {
        for (tag, than) in [("1.0.1", "1.0.0"), ("1.10.0", "1.9.9"), ("v2.0.0", "1.9.9")] {
            let update = newer(&release(tag, RELEASES), than).unwrap();
            assert_eq!(update.version, tag.trim_start_matches('v'));
            assert!(update.link.to_ascii_lowercase().ends_with(shell::DOWNLOAD));
        }
        for tag in ["1.0.0", "0.9.9", "nightly", "1.0.1-beta", ""] {
            assert_eq!(newer(&release(tag, RELEASES), "1.0.0"), None, "{tag}");
        }
        assert_eq!(newer("{\"message\":\"rate limited\"}", "1.0.0"), None);
    }

    #[test]
    fn nothing_comes_from_anywhere_else() {
        assert_eq!(newer(&release("2.0.0", "https://github.com/somebody/mvp/releases/download/"), "1.0.0"), None);
    }
}
