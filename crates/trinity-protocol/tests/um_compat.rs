//! Compatibility with the existing UniMemory application.
//!
//! The differential test loads a real `UniMemory.dll` named by the
//! `UNIMEMORY_DLL` environment variable and compares its mode parser with
//! ours on every input below. Without the variable it reports that it was
//! skipped rather than passing silently.

use trinity_protocol::Mode;

const INPUTS: &[&[u8]] = &[
    b"", b"ON", b"OFF", b"SHADOW", b"on", b"Shadow", b"ON\r\n", b"ON \t\r\n", b"SHADOW\n", b" ON", b"ONN", b"O",
    b"SHADOWS", b"SHADO", b"\r\n", b"ON\0", b"ON\r\nX", b"1234567890123456", b"12345678901234567",
    b"ON              ", b"ON               ", b"SHADOW          ", b"\xFF\xFE", b"OFF\r\n",
];

#[test]
fn parser_matches_documented_rule() {
    assert_eq!(Mode::from_um_text(b"ON\r\n"), Mode::On);
    assert_eq!(Mode::from_um_text(b"SHADOW \t"), Mode::Shadow);
    assert_eq!(Mode::from_um_text(b"on"), Mode::Off);
    assert_eq!(Mode::from_um_text(b"ON               "), Mode::Off); // 17 bytes
    assert_eq!((Mode::Off.um_value(), Mode::Shadow.um_value(), Mode::On.um_value()), (0, 1, 2));
}

#[test]
fn mode_file_is_read_like_um_read_mode() {
    let dir = std::env::temp_dir().join(format!("trinity-mode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("mode.txt");
    for (text, want) in [(&b"SHADOW\r\n"[..], Mode::Shadow), (b"ON", Mode::On), (b"OFF", Mode::Off), (b"ON                    ", Mode::Off)] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(Mode::read_um_file(&path), want);
    }
    assert_eq!(Mode::read_um_file(&dir.join("missing.txt")), Mode::Off);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(windows)]
#[test]
fn differential_against_real_unimemory_dll() {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> isize;
        fn GetProcAddress(module: isize, name: *const u8) -> usize;
        fn FreeLibrary(module: isize) -> i32;
    }
    let Some(dll) = std::env::var_os("UNIMEMORY_DLL") else {
        eprintln!("SKIPPED: set UNIMEMORY_DLL to a UniMemory.dll to run the differential check");
        return;
    };
    let wide: Vec<u16> = dll.encode_wide().chain(Some(0)).collect();
    // SAFETY: the DLL is the project's own policy library; the two symbols
    // have the C signatures declared in unimemory.h.
    unsafe {
        let module = LoadLibraryW(wide.as_ptr());
        assert!(module != 0, "could not load {dll:?}");
        let abi = GetProcAddress(module, b"um_abi\0".as_ptr());
        let parse = GetProcAddress(module, b"um_mode_from_text\0".as_ptr());
        assert!(abi != 0 && parse != 0, "expected exports missing");
        let abi: extern "C" fn() -> u32 = std::mem::transmute(abi);
        let parse: extern "C" fn(*const u8, u32) -> u32 = std::mem::transmute(parse);
        assert_eq!(abi(), 1, "this build of Trinity was written against UM_ABI 1");
        for input in INPUTS {
            assert_eq!(parse(input.as_ptr(), input.len() as u32), Mode::from_um_text(input).um_value(), "input {input:?}");
        }
        // The file reader, on the real mode file format.
        let read = GetProcAddress(module, b"um_read_mode\0".as_ptr());
        assert!(read != 0);
        let read: extern "C" fn(*const u16) -> u32 = std::mem::transmute(read);
        let path = std::env::temp_dir().join(format!("trinity-um-{}.txt", std::process::id()));
        for input in INPUTS {
            std::fs::write(&path, input).unwrap();
            let w: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            assert_eq!(read(w.as_ptr()), Mode::read_um_file(&path).um_value(), "file content {input:?}");
        }
        std::fs::remove_file(&path).unwrap();
        FreeLibrary(module);
        eprintln!("differential check ran against {dll:?}: {} inputs, both parsers agree", INPUTS.len());
    }
}
