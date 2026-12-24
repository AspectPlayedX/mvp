//! Gives the exe its icon, its name and version, and its manifest. They go to the linker as a finished resource file, written
//! here byte by byte, so that neither a resource compiler nor another crate is needed.

use std::path::Path;

#[path = "src/mark.rs"]
mod mark;

/// The setup program is built by this file too.
const SETUP: bool = matches!(env!("CARGO_PKG_NAME").as_bytes(), b"setup");
const NAME: &str = if SETUP { "MVP Setup" } else { "MVP" };
const FILE: &str = if SETUP { "MVP-Setup" } else { "mvp" };

// kinds of resource
const ICON: u16 = 3;
const ICON_GROUP: u16 = 14;
const VERSION: u16 = 16;
const MANIFEST: u16 = 24;

const ENGLISH: u16 = 0x0409;
const UTF_16: u16 = 1200;

/// Today's look for the controls in Windows' own dialogs, no asking for administrator rights, sharp on every screen, and
/// paths of any length.
const MANIFEST_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 and 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=../player/build.rs");
    println!("cargo:rerun-if-changed=../player/src/mark.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        return find_mpv();
    }
    // other linkers don't take a resource file as it is; the player runs without one too
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let mut out = Vec::new();
    // an empty entry is how a resource file starts
    resource(&mut out, 0, 0, 0, &[]);
    icon(&mut out);
    resource(&mut out, VERSION, 1, ENGLISH, &version());
    resource(&mut out, MANIFEST, 1, ENGLISH, MANIFEST_XML.as_bytes());
    let file = Path::new(&std::env::var("OUT_DIR").unwrap()).join("player.res");
    std::fs::write(&file, out).unwrap();
    println!("cargo:rustc-link-arg-bins={}", file.display());
}

/// On a Mac Homebrew has it, for the linker and for a player that hasn't been packed. scripts/pack-mac.sh writes another place into
/// the finished player, which needs room for that.
fn find_mpv() {
    println!("cargo:rustc-link-arg-bins=-Wl,-headerpad_max_install_names");
    let mpv = |dir: &&str| Path::new(dir).join("libmpv.dylib").exists();
    if let Some(dir) = ["/opt/homebrew/lib", "/usr/local/lib"].into_iter().find(mpv) {
        println!("cargo:rustc-link-search=native={dir}");
    }
}

fn words(out: &mut Vec<u8>, words: impl IntoIterator<Item = u16>) {
    out.extend(words.into_iter().flat_map(u16::to_le_bytes));
}

fn longs(out: &mut Vec<u8>, longs: impl IntoIterator<Item = u32>) {
    out.extend(longs.into_iter().flat_map(u32::to_le_bytes));
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

fn resource(out: &mut Vec<u8>, kind: u16, id: u16, language: u16, data: &[u8]) {
    longs(out, [data.len() as u32, 32]);
    // 0xFFFF: a number follows instead of a name. The rest is a version and flags nobody reads any more
    words(out, [0xFFFF, kind, 0xFFFF, id, 0, 0, 0, language, 0, 0, 0, 0]);
    out.extend(data);
    pad(out);
}

/// Every size as a bitmap of its own, and the group that lists them, which is what programs ask for.
fn icon(out: &mut Vec<u8>) {
    let mut group = Vec::new();
    words(&mut group, [0, 1, mark::SIZES.len() as u16]);
    for (id, (size, cut)) in (1..).zip(mark::SIZES) {
        let mut bitmap = Vec::new();
        // twice as high as it looks: a mask is expected below the picture, and ignored when the picture has alpha
        longs(&mut bitmap, [40, size, size * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0]);
        for row in mark::rgba(size, cut).chunks((size * 4) as usize).rev() {
            bitmap.extend(row.chunks(4).flat_map(|p| [p[2], p[1], p[0], p[3]]));
        }
        bitmap.resize(bitmap.len() + (size.div_ceil(32) * 4 * size) as usize, 0);
        resource(out, ICON, id, ENGLISH, &bitmap);
        // 256 becomes 0, as the format wants it
        group.extend([size as u8, size as u8, 0, 0]);
        words(&mut group, [1, 32]);
        longs(&mut group, [bitmap.len() as u32]);
        words(&mut group, [id]);
    }
    resource(out, ICON_GROUP, 1, ENGLISH, &group);
}

/// What Explorer and Task Manager show. The version is the one in Cargo.toml.
fn version() -> Vec<u8> {
    let part = |name: &str| std::env::var(format!("CARGO_PKG_VERSION_{name}")).unwrap().parse::<u32>().unwrap();
    let (high, low) = (part("MAJOR") << 16 | part("MINOR"), part("PATCH") << 16);
    let mut numbers = Vec::new();
    // signature, version of the format, file version, product version, no flags, Windows, an application, no date
    longs(&mut numbers, [0xFEEF_04BD, 0x1_0000, high, low, high, low, 0x3F, 0, 0x4_0004, 1, 0, 0, 0]);

    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let text = |name: &str, value: &str| {
        let wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
        let mut bytes = Vec::new();
        words(&mut bytes, wide.iter().copied());
        block(name, true, wide.len(), &bytes, &[])
    };
    let texts = [
        text("FileDescription", NAME),
        text("FileVersion", &version),
        text("InternalName", FILE),
        text("OriginalFilename", &format!("{FILE}.exe")),
        text("ProductName", NAME),
        text("ProductVersion", &version),
    ];
    let table = block(&format!("{ENGLISH:04X}{UTF_16:04X}"), true, 0, &[], &texts);
    let mut language = Vec::new();
    words(&mut language, [ENGLISH, UTF_16]);
    let translation = block("Translation", false, language.len(), &language, &[]);
    let children = [block("StringFileInfo", true, 0, &[], &[table]), block("VarFileInfo", true, 0, &[], &[translation])];
    block("VS_VERSION_INFO", false, numbers.len(), &numbers, &children)
}

/// One node of the version tree. `length` counts words for text and bytes for anything else.
fn block(name: &str, text: bool, length: usize, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    words(&mut out, [0, length as u16, text as u16]);
    words(&mut out, name.encode_utf16().chain([0]));
    pad(&mut out);
    out.extend(value);
    for child in children {
        pad(&mut out);
        out.extend(child);
    }
    let whole = out.len() as u16;
    out[..2].copy_from_slice(&whole.to_le_bytes());
    out
}
