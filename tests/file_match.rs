use lyrsync::lrc::matching_lrc_path;
use std::path::Path;

#[test]
fn maps_m4a_to_sibling_lrc() {
    let audio = Path::new("/tmp/album/song.m4a");
    assert_eq!(matching_lrc_path(audio), Path::new("/tmp/album/song.lrc"));
}

#[test]
fn handles_spaces_and_unicode_file_names() {
    let audio = Path::new("/tmp/Музыка/My Song 01.m4a");
    assert_eq!(
        matching_lrc_path(audio),
        Path::new("/tmp/Музыка/My Song 01.lrc")
    );
}
