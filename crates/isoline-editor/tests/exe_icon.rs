//! The `.ico` that `build.rs` embeds as the Windows exe icon (#192): it must
//! hold the logo's `icon` output at every size Windows asks for.

const ICO: &[u8] = include_bytes!("../assets/isoline.ico");
const WINDOW_ICON: &[u8] = include_bytes!("../assets/icon.png");

/// (size, PNG bytes) for each entry, checking the directory as it goes.
fn entries(ico: &[u8]) -> Vec<(u32, &[u8])> {
    let u16_at = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap());
    assert_eq!((u16_at(0), u16_at(2)), (0, 1), "not an ICONDIR");
    (0..usize::from(u16_at(4)))
        .map(|i| {
            let e = 6 + 16 * i;
            let size = if ico[e] == 0 { 256 } else { u32::from(ico[e]) };
            assert_eq!(ico[e], ico[e + 1], "entry {i} is not square");
            assert_eq!((u16_at(e + 4), u16_at(e + 6)), (1, 32), "entry {i}");
            let (len, offset) = (u32_at(e + 8) as usize, u32_at(e + 12) as usize);
            let png = &ico[offset..offset + len];
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "entry {i} is not a PNG");
            let w = u32::from_be_bytes(png[16..20].try_into().unwrap());
            let h = u32::from_be_bytes(png[20..24].try_into().unwrap());
            assert_eq!((w, h), (size, size), "entry {i}'s PNG size");
            (size, png)
        })
        .collect()
}

#[test]
fn exe_icon_has_every_size() {
    let sizes: Vec<u32> = entries(ICO).iter().map(|(s, _)| *s).collect();
    assert_eq!(sizes, [16, 24, 32, 48, 64, 256]);
}

#[test]
fn exe_icon_matches_the_window_icon() {
    // Both are `examples/logo.isoline`'s `icon` at 256 px: regenerating one
    // without the other fails here (see CONTRIBUTING.md, "The logo").
    let (_, png) = *entries(ICO).last().unwrap();
    assert!(
        png == WINDOW_ICON,
        "isoline.ico's 256 px entry is not assets/icon.png"
    );
}
