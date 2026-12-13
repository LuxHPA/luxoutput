//! Build script: compiles the C and C++ shims over ALSA, CoreAudio and ASIO, and links them
//! with the system ALSA and, for ASIO, the SDK located through `ASIO_SDK_ROOT`. On Android it
//! compiles libopus from the release sources located through `OPUS_SOURCE_ROOT` into a static
//! archive linked into the library.
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
};

/// The libopus release the player decodes with: the one the encoder of the server carries.
const OPUS_VERSION: &str = "1.6.1";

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
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        build_opus();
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

/// Compiles the float decoder and encoder of libopus, without the deep-learning extensions and
/// with portable C only, from the source lists of the release's own makefiles. The compiler,
/// its flags and the archiver are the target's, as cargo-ndk sets them.
fn build_opus() {
    let target = env::var("TARGET").expect("Cargo TARGET");
    // cargo-ndk names the variables of the target with its triple as is or with underscores.
    let names = [target.clone(), target.replace('-', "_")];
    let variable = |tool: &str| {
        names
            .iter()
            .map(|triple| format!("{tool}_{triple}"))
            .inspect(|name| println!("cargo:rerun-if-env-changed={name}"))
            .find_map(env::var_os)
    };
    println!("cargo:rerun-if-env-changed=OPUS_SOURCE_ROOT");
    let root = PathBuf::from(
        env::var_os("OPUS_SOURCE_ROOT")
            .expect("opus requires explicit OPUS_SOURCE_ROOT; no source download"),
    );
    let version = fs::read_to_string(root.join("package_version"))
        .expect("read package_version of OPUS_SOURCE_ROOT");
    assert_eq!(
        version.trim(),
        format!("PACKAGE_VERSION=\"{OPUS_VERSION}\""),
        "OPUS_SOURCE_ROOT is not libopus {OPUS_VERSION}"
    );
    let cc = variable("CC").expect("opus requires explicit target CC");
    let ar = variable("AR").expect("opus requires explicit target AR");
    let cflags = variable("CFLAGS")
        .map(|flags| flags.into_string().expect("target CFLAGS UTF-8"))
        .unwrap_or_default();
    let mut sources = Vec::new();
    for (list, names) in [
        ("celt_sources.mk", &["CELT_SOURCES"][..]),
        (
            "silk_sources.mk",
            &["SILK_SOURCES", "SILK_SOURCES_FLOAT"][..],
        ),
        (
            "opus_sources.mk",
            &["OPUS_SOURCES", "OPUS_SOURCES_FLOAT"][..],
        ),
    ] {
        let path = root.join(list);
        println!("cargo:rerun-if-changed={}", path.display());
        let text = fs::read_to_string(&path).expect("read libopus source list");
        // A list is `NAME = \` followed by one source per line, each but the last ending in `\`.
        for name in names {
            let mut lines = text
                .lines()
                .skip_while(|line| line.split('=').next().map(str::trim) != Some(*name));
            assert!(lines.next().is_some(), "{list} has no {name}");
            for line in lines {
                let source = line.trim().trim_end_matches('\\').trim();
                if source.is_empty() {
                    break;
                }
                sources.push(source.to_owned());
                if !line.trim_end().ends_with('\\') {
                    break;
                }
            }
        }
    }
    assert!(
        sources.iter().any(|source| source == "src/opus_decoder.c"),
        "libopus source lists without the decoder"
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR")).join("opus");
    fs::create_dir_all(&out).expect("create the libopus object directory");
    let objects: Vec<PathBuf> = sources
        .iter()
        .map(|source| out.join(source.replace(['/', '.'], "_") + ".o"))
        .collect();
    let compile = |source: &str, object: &Path| -> Child {
        Command::new(&cc)
            .args(cflags.split_whitespace())
            .args([
                "-std=gnu99",
                "-O2",
                "-fPIC",
                "-fvisibility=hidden",
                "-fstack-protector-strong",
                "-D_FORTIFY_SOURCE=2",
                "-DOPUS_BUILD",
                "-DVAR_ARRAYS",
                "-DENABLE_HARDENING",
                "-DHAVE_LRINT",
                "-DHAVE_LRINTF",
            ])
            .args(
                ["include", ".", "celt", "silk", "silk/float", "dnn"].map(|dir| {
                    let mut flag = std::ffi::OsString::from("-I");
                    flag.push(root.join(dir));
                    flag
                }),
            )
            .arg("-c")
            .arg(root.join(source))
            .arg("-o")
            .arg(object)
            .spawn()
            .expect("execute libopus CC")
    };
    let parallel = thread::available_parallelism().map_or(1, usize::from);
    for (sources, objects) in sources.chunks(parallel).zip(objects.chunks(parallel)) {
        let children: Vec<Child> = sources
            .iter()
            .zip(objects)
            .map(|(source, object)| compile(source, object))
            .collect();
        for mut child in children {
            assert!(
                child.wait().expect("wait for libopus CC").success(),
                "libopus compilation failed"
            );
        }
    }
    let archive = out.join("libluxoutput_opus.a");
    // A rebuild replaces the archive instead of adding to it.
    if archive.exists() {
        fs::remove_file(&archive).expect("remove the old libopus archive");
    }
    assert!(
        Command::new(ar)
            .arg("crs")
            .arg(&archive)
            .args(&objects)
            .status()
            .expect("execute libopus AR")
            .success(),
        "libopus archive failed"
    );
    link_archive(archive);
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
