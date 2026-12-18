// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Build script: compiles the C and C++ shims over ALSA, CoreAudio and ASIO, and links them
//! with the system ALSA and, for ASIO, the SDK located through `ASIO_SDK_ROOT`.
use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var_os("CARGO_FEATURE_ASIO").is_some()
        && env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
    {
        build_asio();
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        build_coreaudio();
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        build_alsa();
    }
}

fn build_asio() {
    for name in ["ASIO_SDK_ROOT", "CXX", "AR"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    for path in ["native/asio_shim.h", "native/asio_shim.cpp"] {
        println!("cargo:rerun-if-changed={path}");
    }
    let root = PathBuf::from(
        env::var_os("ASIO_SDK_ROOT")
            .expect("asio requires explicit ASIO_SDK_ROOT; no SDK download"),
    );
    for header in ["asio.h", "iasiodrv.h", "asiosys.h"] {
        let path = root.join("common").join(header);
        assert!(path.is_file(), "missing ASIO header: {}", path.display());
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let cxx = env::var_os("CXX").expect("asio requires explicit target CXX");
    let ar = env::var_os("AR").expect("asio requires explicit target AR");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let object = out.join(if msvc { "asio_shim.obj" } else { "asio_shim.o" });
    let archive = out.join(if msvc {
        "player_asio_shim.lib"
    } else {
        "libplayer_asio_shim.a"
    });
    let mut compiler = Command::new(&cxx);
    if msvc {
        compiler
            .args([
                "/nologo",
                "/std:c++17",
                "/MT",
                "/W4",
                "/WX",
                "/EHsc",
                "/c",
                "native/asio_shim.cpp",
            ])
            .arg(format!("/I{}", root.join("common").display()))
            .arg(format!("/Fo{}", object.display()));
    } else {
        compiler
            .args([
                "-std=c++17",
                "-O2",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-fexceptions",
                "-fno-rtti",
                "-c",
                "native/asio_shim.cpp",
                "-I",
            ])
            .arg(root.join("common"))
            .arg("-o")
            .arg(&object);
    }
    assert!(
        compiler.status().expect("execute ASIO CXX").success(),
        "ASIO shim compilation failed"
    );
    let mut archiver = Command::new(ar);
    if msvc {
        archiver
            .arg("/nologo")
            .arg(format!("/OUT:{}", archive.display()));
    } else {
        archiver.arg("crs").arg(&archive);
    }
    assert!(
        archiver
            .arg(object)
            .status()
            .expect("execute ASIO AR")
            .success(),
        "ASIO shim archive failed"
    );
    link_archive(archive);
    if msvc {
        println!("cargo:rustc-link-lib=static=libcpmt");
    } else {
        // The static C++ runtime archives are located through the target compiler, so that
        // the link uses the target's own runtime instead of a host library or a shared one.
        let libraries: &[&str] = if env::var("CARGO_CFG_TARGET_ABI").as_deref() == Ok("llvm") {
            assert!(
                env::var("CARGO_CFG_TARGET_FEATURE")
                    .unwrap_or_default()
                    .split(',')
                    .any(|feature| feature == "crt-static"),
                "ASIO Windows LLVM requires -Ctarget-feature=+crt-static and static target runtime linkage"
            );
            &["libc++.a", "libc++abi.a", "libunwind.a"]
        } else {
            &["libstdc++.a", "libgcc_eh.a"]
        };
        for library in libraries {
            let output = Command::new(&cxx)
                .arg(format!("-print-file-name={library}"))
                .output()
                .expect("resolve static C++ runtime");
            assert!(output.status.success(), "CXX runtime lookup failed");
            let path = PathBuf::from(
                String::from_utf8(output.stdout)
                    .expect("runtime path UTF-8")
                    .trim(),
            );
            assert!(
                path.is_absolute() && path.is_file(),
                "missing target static runtime {library}"
            );
            link_archive(path);
        }
    }
    for library in ["ole32", "user32"] {
        println!("cargo:rustc-link-lib={library}");
    }
}

fn build_alsa() {
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=AR");
    println!("cargo:rerun-if-changed=native/alsa_shim.c");
    if env::var_os("HOST") != env::var_os("TARGET") {
        assert!(
            env::var_os("CC").is_some() && env::var_os("AR").is_some(),
            "ALSA cross compilation requires target CC and AR"
        );
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let object = out.join("alsa_shim.o");
    let status = Command::new(env::var_os("CC").unwrap_or_else(|| "cc".into()))
        .args([
            "-std=c11",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fPIC",
            "-c",
            "native/alsa_shim.c",
        ])
        .arg("-o")
        .arg(&object)
        .status()
        .expect("execute ALSA CC");
    assert!(status.success(), "ALSA shim compilation failed");
    let status = Command::new(env::var_os("AR").unwrap_or_else(|| "ar".into()))
        .arg("crs")
        .arg(out.join("libplayer_alsa_shim.a"))
        .arg(object)
        .status()
        .expect("execute ALSA AR");
    assert!(status.success(), "ALSA shim archive failed");
    link_archive(out.join("libplayer_alsa_shim.a"));
    // The system libasound reads the system ALSA configuration.
    println!("cargo:rustc-link-lib=dylib=asound");
}

fn build_coreaudio() {
    if env::var_os("HOST") != env::var_os("TARGET") {
        assert!(
            env::var_os("CC").is_some() && env::var_os("AR").is_some(),
            "cross compilation requires explicit target CC and AR"
        );
    }
    println!("cargo:rerun-if-changed=native/coreaudio_shim.c");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let object = out.join("coreaudio_shim.o");
    let mut compiler = Command::new(env::var_os("CC").unwrap_or_else(|| "cc".into()));
    let status = compiler
        .args([
            "-std=c11",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-c",
            "native/coreaudio_shim.c",
            "-o",
        ])
        .arg(&object)
        .status()
        .expect("execute CoreAudio CC");
    assert!(status.success(), "CoreAudio shim compilation failed");
    let status = Command::new(env::var_os("AR").unwrap_or_else(|| "ar".into()))
        .arg("crs")
        .arg(out.join("libplayer_coreaudio_shim.a"))
        .arg(object)
        .status()
        .expect("execute CoreAudio AR");
    assert!(status.success(), "CoreAudio shim archive failed");
    link_archive(out.join("libplayer_coreaudio_shim.a"));
    for framework in ["AudioToolbox", "CoreAudio", "CoreFoundation"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}

fn link_archive(path: PathBuf) {
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    assert!(
        path.is_file()
            && path
                .extension()
                .is_some_and(|x| x == if msvc { "lib" } else { "a" }),
        "missing/non-static archive: {}",
        path.display()
    );
    let name = path
        .file_stem()
        .and_then(|x| x.to_str())
        .expect("archive name");
    let name = if msvc {
        name
    } else {
        name.strip_prefix("lib").expect("GNU/Unix lib*.a archive")
    };
    println!("cargo:rerun-if-changed={}", path.display());
    println!(
        "cargo:rustc-link-search=native={}",
        path.parent().expect("parent").display()
    );
    println!("cargo:rustc-link-lib=static={name}");
}
