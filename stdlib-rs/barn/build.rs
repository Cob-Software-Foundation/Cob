// barn sits on raylib (built by its own vendored Makefile, position-independent
// so it can live in a shared library) and raygui (a header-only C library,
// compiled via the one-file shim raygui_impl.c).
use std::path::Path;
use std::process::Command;

fn extract_arch_flags(args: &[std::ffi::OsString]) -> Vec<String> {
    let mut flags = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_string_lossy().into_owned();
        if arg == "-arch" {
            flags.push(arg);
            if i + 1 < args.len() {
                i += 1;
                flags.push(args[i].to_string_lossy().into_owned());
            }
        } else if arg.starts_with("-arch=")
            || arg.starts_with("-m")
            || arg.starts_with("--target")
        {
            flags.push(arg);
        }
        i += 1;
    }
    flags
}

fn main() {
    let raylib = Path::new("../../vendor/raylib/src");
    let raygui = Path::new("../../vendor/raygui/src");
    println!("cargo:rerun-if-changed=raygui_impl.c");
    println!("cargo:rerun-if-changed=build.rs");

    let target = std::env::var("TARGET").unwrap_or_default();
    let windows = target.contains("windows");
    let mac = target.contains("apple");

    // Clean any previous build artifacts in raylib so a stale archive or
    // object file from another architecture is not reused.
    let _ = Command::new("make")
        .arg("-C")
        .arg(raylib)
        .arg("clean")
        .status();

    let lib = raylib.join("libraylib.a");

    // Build raylib with the SAME compiler and archiver Cargo uses for this
    // target (CC_<target>, AR_<target>, ...). A bare `cc`/`ar` would pick the
    // host's -- on a cross build (say 32-bit Windows from a 64-bit mingw or
    // x86_64 from Apple Silicon) that produces a library of the wrong
    // architecture.
    let tool = cc::Build::new().get_compiler();
    let cc_path = tool.path().to_string_lossy().into_owned();
    let ar = cc::Build::new().get_archiver();
    let ar_path = ar.get_program().to_string_lossy().into_owned();

    let mut cflags = extract_arch_flags(tool.args());
    if !windows {
        cflags.insert(0, "-fPIC".to_string());
    }

    // raylib's Makefile works out the OS from the machine it runs on. When the
    // target is another OS (Windows or macOS built on a Linux runner) that would
    // pick X11, so name the target OS explicitly.
    let platform_os = if windows {
        "WINDOWS"
    } else if mac {
        "OSX"
    } else {
        "LINUX"
    };

    let mut cmd = Command::new("make");
    cmd.arg("-C")
        .arg(raylib)
        .arg("PLATFORM=PLATFORM_DESKTOP")
        .arg(format!("PLATFORM_OS={}", platform_os))
        .arg(format!("CC={}", cc_path))
        .arg(format!("AR={}", ar_path));
    if !cflags.is_empty() {
        cmd.arg(format!("CUSTOM_CFLAGS={}", cflags.join(" ")));
    }

    let ok = cmd.status().map(|s| s.success()).unwrap_or(false);
    assert!(
        ok && lib.exists(),
        "building vendor/raylib failed (X11 + OpenGL dev headers installed?)"
    );

    cc::Build::new()
        .file("raygui_impl.c")
        .include(raylib)
        .include(raygui)
        .pic(true)
        .warnings(false)
        .flag_if_supported("-w") // raygui.h is third-party; its warnings aren't ours
        .compile("raygui_impl");

    println!(
        "cargo:rustc-link-search=native={}",
        raylib.canonicalize().unwrap().display()
    );
    println!("cargo:rustc-link-lib=static=raylib");
    if windows {
        for l in ["opengl32", "gdi32", "winmm", "shell32"] {
            println!("cargo:rustc-link-lib={}", l);
        }
    } else if mac {
        for f in ["OpenGL", "Cocoa", "IOKit", "CoreAudio", "CoreVideo", "QuartzCore"] {
            println!("cargo:rustc-link-lib=framework={}", f);
        }
    } else {
        for l in ["GL", "m", "pthread", "dl", "rt", "X11"] {
            println!("cargo:rustc-link-lib={}", l);
        }
    }
}