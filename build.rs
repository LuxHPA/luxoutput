// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Build script: records the git commit of the library in `LUXOUTPUT_COMMIT`, compiles the C
//! and C++ shims over ALSA, CoreAudio and ASIO, and links them with the system ALSA and, for
//! ASIO, the SDK located through `ASIO_SDK_ROOT`.
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    emit_commit();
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

/// Length of the commit hash in the build description.
const COMMIT_LENGTH: usize = 7;

/// Sets `LUXOUTPUT_COMMIT` for the crate: the short hash of the commit of this repository,
/// with `-dirty` when its tracked files differ from it. A tree without its own git repository,
/// such as the sources of a release build, takes the commit from the `LUXOUTPUT_COMMIT` the
/// build passes in, and otherwise is `unknown`.
fn emit_commit() {
    println!("cargo:rerun-if-env-changed=LUXOUTPUT_COMMIT");
    // The library's own inputs: a change to them can make the tree dirty.
    for path in [
        "src",
        "native",
        "include",
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    let commit = git_commit().unwrap_or_else(|| match env::var("LUXOUTPUT_COMMIT") {
        Ok(passed) if !passed.trim().is_empty() => {
            passed.trim().chars().take(COMMIT_LENGTH).collect()
        }
        _ => "unknown".to_owned(),
    });
    println!("cargo:rustc-env=LUXOUTPUT_COMMIT={commit}");
}

/// The commit of the repository rooted at this crate, from git, with the git files that change
/// with it as rerun triggers; none when git or the repository is missing.
fn git_commit() -> Option<String> {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR")?)
        .canonicalize()
        .ok()?;
    // git also finds the repository of a parent folder: the commit is the one of the repository
    // rooted here.
    let top = PathBuf::from(git(&root, &["rev-parse", "--show-toplevel"])?);
    if top.canonicalize().ok()? != root {
        return None;
    }
    let mut watched = vec![git(&root, &["rev-parse", "--git-path", "HEAD"])?];
    if let Some(reference) = git(&root, &["symbolic-ref", "-q", "HEAD"]) {
        watched.push(git(&root, &["rev-parse", "--git-path", &reference])?);
    }
    watched.push(git(&root, &["rev-parse", "--git-path", "packed-refs"])?);
    // Cargo watches the paths that exist; a missing one would count as changed on every build.
    for path in watched {
        let path = root.join(path);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    let hash = git(&root, &["rev-parse", "HEAD"])?;
    let dirty = !git(&root, &["status", "--porcelain", "--untracked-files=no"])?.is_empty();
    let short: String = hash.chars().take(COMMIT_LENGTH).collect();
    Some(if dirty {
        format!("{short}-dirty")
    } else {
        short
    })
}

/// The trimmed output of a git command run in `dir`; none when git fails or is missing.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        // The status reads the index and leaves the file on disk as it is.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|text| text.trim().to_owned())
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
    println!("cargo:rerun-if-changed=native/coreaudio_shim.c");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let object = out.join("coreaudio_shim.o");
    let mut compiler = Command::new(env::var_os("CC").unwrap_or_else(|| "cc".into()));
    if env::var_os("CC").is_none() {
        // The cc of Xcode builds for either processor of the Mac, as -arch names it
        let arch = match env::var("CARGO_CFG_TARGET_ARCH").expect("Cargo target arch").as_str() {
            "aarch64" => "arm64",
            "x86_64" => "x86_64",
            other => panic!("no Mac processor for the target arch {other}"),
        };
        compiler.args(["-arch", arch]);
    }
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
