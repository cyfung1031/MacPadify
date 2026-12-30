//! The icon and version information that `build.rs` puts into the exe.

#[path = "../resources.rs"]
mod resources;

const ICO: &[u8] = include_bytes!("../../../assets/macpadify.ico");

fn u16_at(b: &[u8], at: usize) -> usize {
    usize::from(u16::from_le_bytes([b[at], b[at + 1]]))
}

/// `(type, name, data)` of every resource.
fn read(res: &[u8]) -> Vec<(usize, usize, &[u8])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < res.len() {
        assert_eq!(at % 4, 0);
        let len = u16_at(res, at) | u16_at(res, at + 2) << 16;
        assert_eq!(u16_at(res, at + 4), 32, "header size");
        let data = &res[at + 32..at + 32 + len];
        out.push((u16_at(res, at + 10), u16_at(res, at + 14), data));
        at = (at + 32 + len).next_multiple_of(4);
    }
    out
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Checks the nesting of a version block and returns its length.
fn check_block(b: &[u8]) -> usize {
    let len = u16_at(b, 0);
    let text = u16_at(b, 4) == 1;
    let value = u16_at(b, 2) * if text { 2 } else { 1 };
    let mut at = 6;
    while u16_at(b, at) != 0 {
        at += 2;
    }
    at = (at + 2).next_multiple_of(4).min(len) + value;
    while at < len {
        at = at.next_multiple_of(4);
        at += check_block(&b[at..]);
    }
    assert_eq!(at, len, "blocks end where they say");
    len
}

#[test]
fn the_icon_has_every_size_and_the_version_is_there() {
    let res = resources::res_file(ICO, [1, 2, 3, 0], &[("ProductName", "MacPadify")]);
    let all = read(&res);
    assert_eq!(all[0], (0, 0, &[][..]));
    let icons: Vec<_> = all.iter().filter(|r| r.0 == 3).collect();
    let group = all.iter().find(|r| r.0 == 14).expect("a group").2;
    assert_eq!(u16_at(group, 4), icons.len());
    assert_eq!(group.len(), 6 + 14 * icons.len());
    let mut sizes = Vec::new();
    for (i, entry) in group[6..].as_chunks::<14>().0.iter().enumerate() {
        sizes.push(entry[0]);
        assert_eq!(u16_at(entry, 12), icons[i].1, "the id of its image");
        assert_eq!(u16_at(entry, 8), icons[i].2.len(), "the size of its image");
    }
    assert_eq!(sizes, [16, 20, 24, 32, 40, 48, 64, 0], "0 stands for 256");

    let version = all.iter().find(|r| r.0 == 16).expect("a version").2;
    assert_eq!(check_block(version), version.len());
    // VS_FIXEDFILEINFO comes after the header and "VS_VERSION_INFO", at 40.
    assert_eq!(version[40..44], 0xFEEF_04BD_u32.to_le_bytes());
    assert_eq!(version[48..56], [2, 0, 1, 0, 0, 0, 3, 0]);
    let name = utf16("MacPadify\0");
    assert!(version.windows(name.len()).any(|w| w == name));
}
