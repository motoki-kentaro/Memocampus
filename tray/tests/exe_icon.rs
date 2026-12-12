//! The built tray executable carries the product icon `assets/memocampus.ico` and its application
//! manifest `memocampus-tray.manifest` (see `build.rs`). Reads the executable as data only: nothing
//! is started, no window or notification icon is made. (`cargo test --release --test exe_icon`
//! checks the release executable the same way.)
#![cfg(all(windows, target_env = "msvc"))]

use std::{os::windows::ffi::OsStrExt, path::{Path, PathBuf}};
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{
    EnumResourceLanguagesW, EnumResourceNamesW, FindResourceW, LoadLibraryExW, LoadResource,
    LockResource, SizeofResource, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{RT_GROUP_ICON, RT_ICON, RT_MANIFEST};

/// The executable, loaded as data (no code runs); freed by the caller. Packaging can override the
/// Cargo-built default so this same contract checks the exact staged executable that Inno packs.
fn load_exe() -> *mut core::ffi::c_void {
    let path = std::env::var_os("MEMOCAMPUS_ICON_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_memocampus-tray")));
    let exe: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let flags = LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE;
    let module = unsafe { LoadLibraryExW(exe.as_ptr(), std::ptr::null_mut(), flags) };
    assert!(!module.is_null(), "load the executable as data");
    module
}

unsafe extern "system" fn count_name(
    _module: *mut core::ffi::c_void,
    _kind: *const u16,
    name: *const u16,
    count: isize,
) -> i32 {
    // Integer ids only (a string name would be a pointer above 0xFFFF).
    let ids = &mut *(count as *mut Vec<usize>);
    ids.push(name as usize);
    1
}

unsafe extern "system" fn count_language(
    _module: *mut core::ffi::c_void,
    _kind: *const u16,
    _name: *const u16,
    _language: u16,
    count: isize,
) -> i32 {
    *(count as *mut usize) += 1;
    1
}

#[test]
fn the_tray_executable_carries_one_manifest_for_common_controls_6_per_monitor_v2_and_as_invoker() {
    let module = load_exe();
    // Exactly one manifest resource: id 1, in one language (no second one made by the linker).
    let mut names: Vec<usize> = Vec::new();
    unsafe {
        EnumResourceNamesW(
            module,
            RT_MANIFEST,
            Some(count_name),
            &mut names as *mut Vec<usize> as isize,
        )
    };
    assert_eq!(names, [1], "one RT_MANIFEST, id 1");
    let mut languages = 0usize;
    unsafe {
        EnumResourceLanguagesW(
            module,
            RT_MANIFEST,
            1 as _,
            Some(count_language),
            &mut languages as *mut usize as isize,
        )
    };
    assert_eq!(languages, 1, "in one language");
    let manifest = resource(module, RT_MANIFEST, 1).expect("manifest 1");
    let text = String::from_utf8(manifest.clone()).expect("UTF-8");
    let source =
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("memocampus-tray.manifest"))
            .unwrap();
    assert_eq!(
        manifest, source,
        "the manifest embedded is the file's, byte for byte"
    );
    // What it declares, as Windows reads it.
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(compact.contains(
        r#"name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df""#
    ));
    assert!(compact.contains(
        r#"<dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>"#
    ));
    assert!(compact.contains(r#"<requestedExecutionLevel level="asInvoker" uiAccess="false"/>"#));
    assert!(!text.contains("requireAdministrator") && !text.contains("highestAvailable"));
    assert!(text.starts_with("<?xml"), "no byte order mark");
    // The icon is still there next to it (its own test checks it byte for byte).
    assert!(resource(module, RT_GROUP_ICON, 1).is_some());
    unsafe { FreeLibrary(module) };
}

/// Reads resource `id` of `kind` from a module loaded as data; `None` if it does not exist.
fn resource(module: *mut core::ffi::c_void, kind: *const u16, id: u16) -> Option<Vec<u8>> {
    unsafe {
        let info = FindResourceW(module, id as usize as *const u16, kind);
        if info.is_null() {
            return None;
        }
        let data = LockResource(LoadResource(module, info)) as *const u8;
        assert!(!data.is_null());
        Some(std::slice::from_raw_parts(data, SizeofResource(module, info) as usize).to_vec())
    }
}

#[test]
fn the_tray_executable_carries_the_memocampus_icon() {
    let ico = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/memocampus.ico"))
        .unwrap();
    let u32_at = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let sizes: Vec<u8> = (0..count).map(|index| ico[6 + 16 * index]).collect();
    assert_eq!(sizes, [16, 24, 32, 48, 64, 128, 0], "0 stands for 256 px");

    let module = load_exe();

    let group = resource(module, RT_GROUP_ICON, 1).expect("icon group 1");
    assert_eq!(&group[..6], &ico[..6], "same header and image count");
    assert_eq!(group.len(), 6 + 14 * count);
    for index in 0..count {
        let entry = &group[6 + 14 * index..6 + 14 * (index + 1)];
        assert_eq!(&entry[..12], &ico[6 + 16 * index..6 + 16 * index + 12]);
        let id = u16::from_le_bytes([entry[12], entry[13]]);
        let (size, offset) = (u32_at(6 + 16 * index + 8), u32_at(6 + 16 * index + 12));
        let image = resource(module, RT_ICON, id).expect("icon image");
        assert!(
            image == ico[offset..offset + size],
            "image {index} is the ICO's, byte for byte"
        );
    }
    unsafe { FreeLibrary(module) };
}
