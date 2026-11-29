fn main() {
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => {
            for file in [
                "native/macos_display.m",
                "native/macos_cursor.m",
                "native/macos_audio.m",
                "native/macos_gamepad.m",
                "native/macos_privacy.m",
                "native/macos_power.m",
                "native/macos_clipboard.m",
                "native/macos_drop.m",
            ] {
                println!("cargo:rerun-if-changed={file}");
            }
            cc::Build::new()
                .flag("-fobjc-arc")
                .file("native/macos_display.m")
                .file("native/macos_cursor.m")
                .file("native/macos_audio.m")
                .file("native/macos_gamepad.m")
                .file("native/macos_privacy.m")
                .file("native/macos_power.m")
                .file("native/macos_clipboard.m")
                .file("native/macos_drop.m")
                .compile("remoters_engine_macos");
            for fw in [
                "Foundation",
                "CoreGraphics",
                "CoreVideo",
                "ApplicationServices",
                "AppKit",
                "AudioToolbox",
                "CoreAudio",
                "AVFoundation",
                "CoreMedia",
                "GameController",
                "IOKit",
                "SystemConfiguration",
            ] {
                println!("cargo:rustc-link-lib=framework={fw}");
            }
            // ScreenCaptureKit uses Swift concurrency from the macOS runtime.
            println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
        }
        Ok("windows") => {
            for file in [
                "native/windows_display.cpp",
                "native/windows_audio.cpp",
                "native/windows_gamepad.cpp",
                "native/windows_file_transfer.cpp",
            ] {
                println!("cargo:rerun-if-changed={file}");
            }
            cc::Build::new()
                .cpp(true)
                .std("c++17")
                .flag("/EHsc")
                .file("native/windows_display.cpp")
                .file("native/windows_audio.cpp")
                .file("native/windows_gamepad.cpp")
                .file("native/windows_file_transfer.cpp")
                .compile("remoters_engine_windows");
            for library in [
                "ole32", "oleaut32", "uuid", "user32", "gdi32", "setupapi", "shell32",
            ] {
                println!("cargo:rustc-link-lib={library}");
            }
        }
        Ok("linux") => {
            println!("cargo:rerun-if-changed=native/linux_gamepad.c");
            println!("cargo:rerun-if-changed=native/linux_pipewire.c");
            cc::Build::new()
                .file("native/linux_gamepad.c")
                .compile("remoters_engine_linux_gamepad");

            let mut pw_build = cc::Build::new();
            pw_build.file("native/linux_pipewire.c");
            let cflags = std::process::Command::new("pkg-config")
                .args(["--cflags", "libpipewire-0.3"])
                .output();
            if let Ok(output) = cflags
                && output.status.success()
            {
                for flag in String::from_utf8_lossy(&output.stdout).split_whitespace() {
                    pw_build.flag(flag);
                }
            } else {
                pw_build.include("/usr/include/pipewire-0.3");
                pw_build.include("/usr/include/spa-0.2");
            }
            pw_build.compile("remoters_engine_linux_pipewire");
            println!("cargo:rustc-link-lib=pipewire-0.3");
        }
        _ => {}
    }
}
