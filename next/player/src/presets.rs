//! Blur configs saved under a name: one file each in the folder blur beside the settings, in Blur's own form, so that
//! they can be passed on and pasted there as well. What was used last is kept beside them, saved or not.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use recoder::BlurConfig;

use crate::settings;

/// Blur's own defaults, and what is set in Blur itself. Neither is a file here.
pub const DEFAULT: &str = "Default";
pub const FROM_BLUR: &str = "From Blur";

const TAKEN: &str = "Name Already Used";

#[derive(Default)]
pub struct Presets {
    /// None where Windows has no place for it: then nothing can be saved
    folder: Option<PathBuf>,
    names: Vec<String>,
}

impl Presets {
    pub fn of_user() -> Presets {
        Presets::new(settings::folder())
    }

    /// `own`: the player's own folder
    pub fn new(own: Option<PathBuf>) -> Presets {
        let mut presets = Presets { folder: own.map(|own| own.join("blur")), names: Vec::new() };
        presets.look();
        presets
    }

    fn look(&mut self) {
        let read = self.folder.as_ref().and_then(|folder| fs::read_dir(folder).ok());
        let is_config = |path: &PathBuf| path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("cfg"));
        let paths = read.into_iter().flatten().flatten().map(|entry| entry.path()).filter(is_config);
        self.names = paths.filter_map(|path| Some(path.file_stem()?.to_string_lossy().into_owned())).collect();
        self.names.sort_by_key(|name| name.to_lowercase());
    }

    /// The saved ones, by the alphabet.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    fn file(&self, name: &str) -> Option<PathBuf> {
        Some(self.folder.as_ref()?.join(format!("{name}.cfg")))
    }

    pub fn load(&self, name: &str) -> Option<BlurConfig> {
        match name {
            DEFAULT => Some(BlurConfig::default()),
            FROM_BLUR => recoder::BlurEngine::own_config(),
            name => read(&self.file(name)?),
        }
    }

    /// A name for something new. Windows has the last word on it; the error is for the screen.
    fn free(&self, typed: &str, except: Option<&str>) -> Result<String, String> {
        if typed.trim().is_empty() {
            return Err("Name It First".into());
        }
        let name = recoder::file_name(typed.trim(), "");
        let same = |other: &str| other.to_lowercase() == name.to_lowercase();
        let taken = [DEFAULT, FROM_BLUR].into_iter().chain(self.names.iter().map(String::as_str)).any(|n| same(n) && Some(n) != except);
        if taken { Err(TAKEN.into()) } else { Ok(name) }
    }

    /// Returns the name it got.
    pub fn save_as(&mut self, typed: &str, config: &BlurConfig) -> Result<String, String> {
        let name = self.free(typed, None)?;
        self.save(&name, config)?;
        Ok(name)
    }

    /// Over the one that has this name.
    pub fn save(&mut self, name: &str, config: &BlurConfig) -> Result<(), String> {
        let file = self.file(name).ok_or(NOT_SAVED)?;
        settings::replace(&file, &config.text(true)).map_err(|_| NOT_SAVED)?;
        self.look();
        Ok(())
    }

    pub fn rename(&mut self, name: &str, typed: &str) -> Result<String, String> {
        let new = self.free(typed, Some(name))?;
        let (from, to) = self.file(name).zip(self.file(&new)).ok_or(NOT_SAVED)?;
        fs::rename(from, to).map_err(|e| if e.kind() == ErrorKind::NotFound { "Preset Not Found" } else { NOT_SAVED })?;
        self.look();
        Ok(new)
    }

    /// It is no longer one of them from now on; its file is for the caller to throw away.
    pub fn take_out(&mut self, name: &str) -> Option<PathBuf> {
        let file = self.file(name).filter(|_| self.has(name))?;
        self.names.retain(|n| n != name);
        Some(file)
    }

    /// The config last used, whether it has been saved or not.
    pub fn last(&self) -> Option<BlurConfig> {
        read(&self.last_file()?)
    }

    pub fn keep_last(&self, config: &BlurConfig) {
        if let Some(file) = self.last_file().filter(|_| self.last().as_ref() != Some(config)) {
            let _ = settings::replace(&file, &config.text(true));
        }
    }

    fn last_file(&self) -> Option<PathBuf> {
        Some(self.folder.as_ref()?.with_file_name("blur-last.cfg"))
    }
}

const NOT_SAVED: &str = "Can't Save Preset";

fn read(file: &Path) -> Option<BlurConfig> {
    BlurConfig::parse(&String::from_utf8_lossy(&fs::read(file).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_saved_renamed_and_thrown_away() {
        let own = std::env::temp_dir().join(format!("mvp-next-presets-{}", std::process::id()));
        let _ = fs::remove_dir_all(&own);
        let mut presets = Presets::new(Some(own.clone()));
        assert!(presets.names().is_empty() && presets.last().is_none());
        let (soft, hard) = (BlurConfig { amount: 0.4, ..BlurConfig::default() }, BlurConfig { amount: 1.6, ..BlurConfig::default() });
        assert_eq!(presets.save_as(" Valorant: 60 fps? ", &soft), Ok("Valorant 60 fps".into()));
        assert_eq!(presets.save_as("dbd", &hard), Ok("dbd".into()));
        assert_eq!(presets.names(), ["dbd", "Valorant 60 fps"]);
        assert_eq!(presets.load("Valorant 60 fps"), Some(soft.clone()));
        for (typed, why) in [("DBD", TAKEN), ("default", TAKEN), ("  ", "Name It First")] {
            assert_eq!(presets.save_as(typed, &soft), Err(why.into()), "{typed}");
        }
        // over itself, and then under another name, if only in another case
        presets.save("dbd", &soft).unwrap();
        assert_eq!(presets.rename("dbd", "DbD"), Ok("DbD".into()));
        assert_eq!(presets.rename("DbD", "valorant 60 fps"), Err(TAKEN.into()));
        assert_eq!(presets.load("DbD"), Some(soft.clone()));
        fs::remove_file(presets.take_out("DbD").unwrap()).unwrap();
        assert_eq!(presets.names(), ["Valorant 60 fps"]);
        assert!(presets.take_out("DbD").is_none() && presets.take_out(DEFAULT).is_none());

        presets.keep_last(&hard);
        assert_eq!(Presets::new(Some(own.clone())).last(), Some(hard));
        // that one is no preset
        assert_eq!(Presets::new(Some(own.clone())).names(), ["Valorant 60 fps"]);
        assert_eq!(presets.load(DEFAULT), Some(BlurConfig::default()));
        fs::remove_dir_all(&own).unwrap();
        assert!(Presets::new(None).save("x", &soft).is_err());
    }
}
