fn env_flag_is_true(name: &str) -> bool {
    let Ok(val) = std::env::var(name) else {
        return false;
    };
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=tauri.conf.json");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-env-changed=WINZEN_AS_INVOKER");
    println!("cargo:rerun-if-env-changed=WINZEN_REQUIRE_ADMIN");

    let is_release = std::env::var("PROFILE").as_deref() == Ok("release");
    let force_as_invoker = env_flag_is_true("WINZEN_AS_INVOKER");
    let force_require_admin = env_flag_is_true("WINZEN_REQUIRE_ADMIN");

    let use_as_invoker = force_as_invoker || (!force_require_admin && !is_release && !is_elevated());

    let raw_manifest = include_str!("app.manifest");
    let manifest = if use_as_invoker {
        raw_manifest.replace(
            r#"<requestedExecutionLevel level="requireAdministrator" uiAccess="false" />"#,
            r#"<requestedExecutionLevel level="asInvoker" uiAccess="false" />"#,
        )
    } else {
        raw_manifest.to_string()
    };

    let mut windows = tauri_build::WindowsAttributes::new();
    windows = windows.app_manifest(&manifest);
    let attrs = tauri_build::Attributes::new().windows_attributes(windows);
    tauri_build::try_build(attrs).expect("failed to run build script");
}

#[cfg(windows)]
fn is_elevated() -> bool {
    use std::mem::size_of;
    #[repr(C)]
    struct TokenElevationStruct {
        token_is_elevated: u32,
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(
            process_handle: *mut std::ffi::c_void,
            desired_access: u32,
            token_handle: *mut *mut std::ffi::c_void,
        ) -> i32;
        fn GetTokenInformation(
            token_handle: *mut std::ffi::c_void,
            token_information_class: u32,
            token_information: *mut std::ffi::c_void,
            token_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }

    unsafe {
        let mut token = std::ptr::null_mut();
        // TOKEN_QUERY = 0x0008
        if OpenProcessToken(GetCurrentProcess(), 0x0008, &mut token) != 0 {
            let mut elevation = TokenElevationStruct { token_is_elevated: 0 };
            let mut ret_len = 0u32;
            // TokenElevation class = 20
            let success = GetTokenInformation(
                token,
                20,
                &mut elevation as *mut _ as *mut _,
                size_of::<TokenElevationStruct>() as u32,
                &mut ret_len,
            ) != 0;
            let _ = CloseHandle(token);
            if success {
                return elevation.token_is_elevated != 0;
            }
        }
    }
    false
}

#[cfg(not(windows))]
fn is_elevated() -> bool {
    false
}
