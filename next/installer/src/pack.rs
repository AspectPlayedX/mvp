//! The files to install, compressed and appended to the setup program itself, so that there is one file to download.
//!
//! Behind the program come the files in pieces, then a list with a line for each file (name, size, length of every piece),
//! then the length of that list and `MAGIC`. Windows' own compression (LZMS) does the work, so it takes no other crate.
//! shortcut: a signature is appended to a program as well and would hide the list; look for it before the signature then.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::thread;

use windows::Win32::Storage::Compression::*;

const MAGIC: &[u8; 8] = b"MVPSETUP";
/// Small enough for progress to be shown, large enough to compress well.
const PIECE: usize = 16 << 20;
const THREADS: usize = 4;

struct Entry {
    name: String,
    size: u64,
    pieces: Vec<usize>,
}

pub struct Pack {
    file: File,
    entries: Vec<Entry>,
    /// how long the program is without the files
    program: u64,
}

fn broken() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "This File Is Incomplete. Download It Again")
}

fn compress(data: &[u8]) -> io::Result<Vec<u8>> {
    // what can't be compressed gets a little longer
    let mut out = vec![0; data.len() + data.len() / 16 + 4096];
    let mut length = 0;
    unsafe {
        let mut c = COMPRESSOR_HANDLE::default();
        CreateCompressor(COMPRESS_ALGORITHM_LZMS, None, &mut c)?;
        let done = Compress(c, Some(data.as_ptr().cast()), data.len(), Some(out.as_mut_ptr().cast()), out.len(), &mut length);
        let _ = CloseCompressor(c);
        done?;
    }
    out.truncate(length);
    Ok(out)
}

fn decompress(data: &[u8], size: usize) -> io::Result<Vec<u8>> {
    let mut out = vec![0; size];
    let mut length = 0;
    unsafe {
        let mut d = DECOMPRESSOR_HANDLE::default();
        CreateDecompressor(COMPRESS_ALGORITHM_LZMS, None, &mut d)?;
        let done = Decompress(d, Some(data.as_ptr().cast()), data.len(), Some(out.as_mut_ptr().cast()), size, Some(&mut length));
        let _ = CloseDecompressor(d);
        done.map_err(|_| broken())?;
    }
    if length == size { Ok(out) } else { Err(broken()) }
}

/// Writes `program` with `files` behind it.
pub fn write(program: &Path, files: &[PathBuf], to: &Path) -> io::Result<()> {
    let mut out = File::create(to)?;
    out.write_all(&fs::read(program)?)?;
    let mut list = String::new();
    for path in files {
        let data = fs::read(path)?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let mut lengths = Vec::new();
        for some in data.chunks(PIECE * THREADS) {
            let packed = thread::scope(|s| {
                let work: Vec<_> = some.chunks(PIECE).map(|piece| s.spawn(move || compress(piece))).collect();
                work.into_iter().map(|w| w.join().expect("compressing doesn't panic")).collect::<io::Result<Vec<_>>>()
            })?;
            for piece in packed {
                out.write_all(&piece)?;
                lengths.push(piece.len().to_string());
            }
        }
        list += &format!("{name}\t{}\t{}\n", data.len(), lengths.join(","));
    }
    out.write_all(list.as_bytes())?;
    out.write_all(&(list.len() as u64).to_le_bytes())?;
    out.write_all(MAGIC)
}

impl Pack {
    pub fn open(path: &Path) -> io::Result<Pack> {
        let mut file = File::open(path)?;
        let whole = file.metadata()?.len();
        let mut end = [0; 16];
        file.seek(SeekFrom::Start(whole.checked_sub(16).ok_or_else(broken)?))?;
        file.read_exact(&mut end)?;
        if &end[8..] != MAGIC {
            return Err(broken());
        }
        let length = u64::from_le_bytes(end[..8].try_into().expect("eight bytes"));
        let start = (whole - 16).checked_sub(length).ok_or_else(broken)?;
        file.seek(SeekFrom::Start(start))?;
        let mut list = String::new();
        (&file).take(length).read_to_string(&mut list)?;
        let entry = |line: &str| {
            let mut parts = line.split('\t');
            let (name, size, pieces) = (parts.next()?, parts.next()?.parse().ok()?, parts.next()?);
            let pieces = pieces.split(',').filter(|p| !p.is_empty()).map(|p| p.parse().ok()).collect::<Option<Vec<usize>>>()?;
            Some(Entry { name: name.into(), size, pieces })
        };
        let entries = list.lines().map(entry).collect::<Option<Vec<_>>>().ok_or_else(broken)?;
        let packed: u64 = entries.iter().flat_map(|e| &e.pieces).map(|p| *p as u64).sum();
        Ok(Pack { file, entries, program: start.checked_sub(packed).ok_or_else(broken)? })
    }

    /// How much the files take up once they are installed.
    pub fn size(&self) -> u64 {
        self.size_of(|_| true)
    }

    /// The same for some of them, by their names.
    pub fn size_of(&self, which: impl Fn(&str) -> bool) -> u64 {
        self.entries.iter().filter(|e| which(&e.name)).map(|e| e.size).sum()
    }

    /// Writes all files into `dir`, and tells how many bytes are done.
    pub fn unpack(&mut self, dir: &Path, mut done: impl FnMut(u64)) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(self.program))?;
        let mut total = 0;
        for entry in &self.entries {
            let mut out = File::create(dir.join(&entry.name))?;
            let mut left = entry.size as usize;
            for length in &entry.pieces {
                let mut packed = vec![0; *length];
                self.file.read_exact(&mut packed)?;
                let piece = decompress(&packed, left.min(PIECE))?;
                out.write_all(&piece)?;
                left -= piece.len();
                total += piece.len() as u64;
                done(total);
            }
            if left > 0 {
                return Err(broken());
            }
        }
        Ok(())
    }

    /// The program without the files: all that is needed to uninstall.
    pub fn program(&mut self) -> io::Result<Vec<u8>> {
        self.file.seek(SeekFrom::Start(0))?;
        let mut program = Vec::new();
        (&self.file).take(self.program).read_to_end(&mut program)?;
        Ok(program)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_goes_in_comes_out() {
        let dir = std::env::temp_dir().join(format!("mvp-pack-{}", std::process::id()));
        let out = dir.join("out");
        fs::create_dir_all(&out).unwrap();
        // more than one piece, one that can't be compressed, and nothing at all
        let mut seed = 1u32;
        let noise: Vec<u8> = (0..70_000).map(|_| { seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (seed >> 24) as u8 }).collect();
        let long: Vec<u8> = (0..PIECE + 1234).map(|i| (i / 1000) as u8).collect();
        let files = [("long.dll", &long), ("noise.exe", &noise), ("empty.txt", &Vec::new())];
        let paths: Vec<PathBuf> = files.iter().map(|(name, data)| { let p = dir.join(name); fs::write(&p, data).unwrap(); p }).collect();
        let (program, setup) = (dir.join("program.exe"), dir.join("setup.exe"));
        fs::write(&program, b"the program").unwrap();
        write(&program, &paths, &setup).unwrap();

        let mut pack = Pack::open(&setup).unwrap();
        assert_eq!(pack.size(), (long.len() + noise.len()) as u64);
        assert_eq!(pack.size_of(|name| name == "noise.exe"), noise.len() as u64);
        let mut last = 0;
        pack.unpack(&out, |done| last = done).unwrap();
        assert_eq!(last, pack.size());
        for (name, data) in files {
            assert!(fs::read(out.join(name)).unwrap() == *data, "{name}");
        }
        assert_eq!(pack.program().unwrap(), b"the program");

        // half a download, a program without files, and a damaged one
        let whole = fs::read(&setup).unwrap();
        fs::write(&setup, &whole[..whole.len() / 2]).unwrap();
        assert!(Pack::open(&setup).is_err());
        assert!(Pack::open(&program).is_err());
        let mut damaged = whole;
        damaged[11..200].fill(0);
        fs::write(&setup, &damaged).unwrap();
        assert!(Pack::open(&setup).unwrap().unpack(&out, |_| {}).is_err());
        drop(pack);
        fs::remove_dir_all(&dir).unwrap();
    }
}
