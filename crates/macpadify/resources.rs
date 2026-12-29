//! Writes a Windows resource file (`.res`) with the exe's icon and version information, in place of
//! the resource compiler `rc.exe`. Used by `build.rs`, and by `tests/resources.rs`.
//!
//! Formats: "Resource file formats", "VS_VERSIONINFO", "RESOURCEHEADER" and "NEWHEADER" in the
//! Windows documentation.

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
/// US English, the language of the version text.
const LANGUAGE: u16 = 0x0409;
/// The code page of the version text: UTF-16.
const UNICODE: u16 = 1200;

/// A `.res` file with the images of the `.ico` file `ico` and version information.
/// `strings` are `StringFileInfo` entries, such as `("ProductName", "MacPadify")`.
pub fn res_file(ico: &[u8], version: [u16; 4], strings: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    // Every 32-bit .res file starts with an empty resource.
    resource(&mut out, 0, 0, 0, 0, &[]);
    let count = u16_at(ico, 4);
    // GRPICONDIR: as in the file, but an entry ends with the id of its RT_ICON resource instead of
    // the place in the file.
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let entry = &ico[6 + 16 * usize::from(i)..][..16];
        let len = u32_at(entry, 8) as usize;
        let at = u32_at(entry, 12) as usize;
        resource(
            &mut out,
            RT_ICON,
            i + 1,
            0x1010,
            LANGUAGE,
            &ico[at..at + len],
        );
        group.extend_from_slice(&entry[..12]);
        group.extend_from_slice(&(i + 1).to_le_bytes());
    }
    resource(&mut out, RT_GROUP_ICON, 1, 0x1030, LANGUAGE, &group);
    let info = version_info(version, strings);
    resource(&mut out, RT_VERSION, 1, 0x0030, LANGUAGE, &info);
    out
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

/// One resource: RESOURCEHEADER with a numeric type and name, then the data.
fn resource(out: &mut Vec<u8>, kind: u16, name: u16, flags: u16, language: u16, data: &[u8]) {
    let mut words = |list: &[u16]| list.iter().for_each(|w| out.extend(w.to_le_bytes()));
    let len = u32::try_from(data.len()).expect("a small resource");
    let [lo, hi] = [len as u16, (len >> 16) as u16];
    words(&[lo, hi, 32, 0]); // DataSize, HeaderSize
    words(&[0xFFFF, kind, 0xFFFF, name]);
    words(&[0, 0, flags, language]); // DataVersion, MemoryFlags, LanguageId
    words(&[0, 0, 0, 0]); // Version, Characteristics
    out.extend_from_slice(data);
    pad(out);
}

fn version_info(v: [u16; 4], strings: &[(&str, &str)]) -> Vec<u8> {
    let high = u32::from(v[0]) << 16 | u32::from(v[1]);
    let low = u32::from(v[2]) << 16 | u32::from(v[3]);
    let fixed: [u32; 13] = [
        0xFEEF_04BD, // signature
        0x0001_0000, // structure version
        high,        // file version
        low,
        high, // product version
        low,
        0x3F,        // the flags that are valid
        0,           // flags
        0x0004_0004, // VOS_NT_WINDOWS32
        1,           // VFT_APP
        0,
        0, // date
        0,
    ];
    let fixed: Vec<u8> = fixed.iter().flat_map(|d| d.to_le_bytes()).collect();
    let strings = strings.iter().map(|(key, text)| {
        let text = utf16(text);
        // The length of a text value counts characters, not bytes.
        block(key, text.len() / 2, true, &text, &[])
    });
    let table = format!("{LANGUAGE:04X}{UNICODE:04X}");
    let table = block(&table, 0, true, &[], &strings.collect::<Vec<_>>());
    let translation: Vec<u8> = [LANGUAGE, UNICODE]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let translation = block("Translation", 4, false, &translation, &[]);
    block(
        "VS_VERSION_INFO",
        fixed.len(),
        false,
        &fixed,
        &[
            block("StringFileInfo", 0, true, &[], &[table]),
            block("VarFileInfo", 0, true, &[], &[translation]),
        ],
    )
}

fn utf16(s: &str) -> Vec<u8> {
    let units = s.encode_utf16().chain([0]);
    units.flat_map(u16::to_le_bytes).collect()
}

/// A block of version information: length, value length, type, key, value, children. The value and
/// every child start at a multiple of four bytes.
fn block(key: &str, value_len: usize, text: bool, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0, 0];
    b.extend((value_len as u16).to_le_bytes());
    b.extend(u16::from(text).to_le_bytes());
    b.extend(utf16(key));
    if !value.is_empty() {
        pad(&mut b);
        b.extend_from_slice(value);
    }
    for child in children {
        pad(&mut b);
        b.extend_from_slice(child);
    }
    let len = u16::try_from(b.len()).expect("short version information");
    b[..2].copy_from_slice(&len.to_le_bytes());
    b
}
