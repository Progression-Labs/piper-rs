use cmake::Config;
use glob::glob;
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

macro_rules! debug_log {
    ($($arg:tt)*) => {
        if std::env::var("BUILD_DEBUG").is_ok() {
            println!("cargo:warning=[DEBUG] {}", format!($($arg)*));
        }
    };
}

fn get_cargo_target_dir() -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR")?);
    let profile = std::env::var("PROFILE")?;
    let mut target_dir = None;
    let mut sub_path = out_dir.as_path();
    while let Some(parent) = sub_path.parent() {
        if parent.ends_with(&profile) {
            target_dir = Some(parent);
            break;
        }
        sub_path = parent;
    }
    let target_dir = target_dir.ok_or("not found")?;
    Ok(target_dir.to_path_buf())
}

/// Copies `src` to `dst`, whole or not at all: it is copied beside `dst` and renamed when the copy
/// is done. `dst` is taken as made wherever it exists, so a build stopped halfway through a copy
/// must not leave one there: every later build in that target directory failed on it.
fn copy_folder(src: &Path, dst: &Path) {
    let partial = dst.with_extension("partial");
    if partial.exists() {
        std::fs::remove_dir_all(&partial).expect("removing an unfinished copy");
    }
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("robocopy.exe", &["/e"])
    } else {
        ("cp", &["-rf"])
    };
    // robocopy takes its options in any place, and cp makes `partial` the copy as it is not there.
    let status = Command::new(program)
        .args(args)
        .arg(src)
        .arg(&partial)
        .status()
        .unwrap_or_else(|e| panic!("running {program}: {e}"));
    // robocopy's codes below 8 say what it copied; 8 and up are failures.
    let copied = status.success() || (cfg!(windows) && status.code().is_some_and(|c| c < 8));
    assert!(
        copied,
        "copying {} to {}: {program} ended with {status}",
        src.display(),
        partial.display()
    );
    std::fs::rename(&partial, dst).expect("naming the finished copy");
}

fn extract_lib_names(out_dir: &Path, build_shared_libs: bool) -> Vec<String> {
    let lib_pattern = if cfg!(windows) {
        "*.lib"
    } else if cfg!(target_os = "macos") {
        if build_shared_libs {
            "*.dylib"
        } else {
            "*.a"
        }
    } else {
        if build_shared_libs {
            "*.so"
        } else {
            "*.a"
        }
    };
    let libs_dir = out_dir.join("lib");
    let pattern = libs_dir.join(lib_pattern);
    debug_log!("Extract libs {}", pattern.display());

    let mut lib_names: Vec<String> = Vec::new();

    // Process the libraries based on the pattern
    for entry in glob(pattern.to_str().unwrap()).unwrap() {
        match entry {
            Ok(path) => {
                let stem = path.file_stem().unwrap();
                let stem_str = stem.to_str().unwrap();

                // Remove the "lib" prefix if present
                let lib_name = if stem_str.starts_with("lib") {
                    stem_str.strip_prefix("lib").unwrap_or(stem_str)
                } else {
                    stem_str
                };
                lib_names.push(lib_name.to_string());
            }
            Err(e) => println!("cargo:warning=error={}", e),
        }
    }
    lib_names
}

fn extract_lib_assets(out_dir: &Path) -> Vec<PathBuf> {
    let shared_lib_pattern = if cfg!(windows) {
        "*.dll"
    } else if cfg!(target_os = "macos") {
        "*.dylib"
    } else {
        "*.so"
    };

    let libs_dir = out_dir.join("lib");
    let pattern = libs_dir.join(shared_lib_pattern);
    debug_log!("Extract lib assets {}", pattern.display());
    let mut files = Vec::new();

    for entry in glob(pattern.to_str().unwrap()).unwrap() {
        match entry {
            Ok(path) => {
                files.push(path);
            }
            Err(e) => eprintln!("cargo:warning=error={}", e),
        }
    }

    files
}

fn macos_link_search_path() -> Option<String> {
    let output = Command::new("clang")
        .arg("--print-search-dirs")
        .output()
        .ok()?;
    if !output.status.success() {
        println!(
            "failed to run 'clang --print-search-dirs', continuing without a link search path"
        );
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if line.contains("libraries: =") {
            let path = line.split('=').nth(1)?;
            return Some(format!("{}/lib/darwin", path));
        }
    }

    println!("failed to determine link search path, continuing without it");
    None
}

/// The libespeak-ng CMakeLists' compiled-in data path made relative (`espeak-ng-data`), in place.
fn neutral_data_path(cmakelists: &Path) {
    let text = std::fs::read_to_string(cmakelists).expect("reading libespeak-ng's CMakeLists.txt");
    let from = "PATH_ESPEAK_DATA=\\\"${CMAKE_INSTALL_PREFIX}/share/espeak-ng-data\\\"";
    let to = "PATH_ESPEAK_DATA=\\\"espeak-ng-data\\\"";
    if text.contains(from) {
        std::fs::write(cmakelists, text.replace(from, to))
            .expect("writing libespeak-ng's CMakeLists.txt");
    } else {
        assert!(
            text.contains(to),
            "libespeak-ng's CMakeLists.txt no longer sets PATH_ESPEAK_DATA as this script expects"
        );
    }
}

/// `espeak_ng_data.rs`: every file of the built data directory, by its path in it, as bytes
/// compiled into the crate (`ESPEAK_NG_DATA`), and an id of their content (`ESPEAK_NG_DATA_ID`),
/// so espeak-rs puts the data where it can find it at run time. The generated code names the
/// files by `OUT_DIR` at compile time only: no path of this build is in the crate.
fn embed_data(data: &Path, rs: &Path) {
    let mut files = Vec::new();
    let mut pending = vec![data.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("reading espeak-ng-data") {
            let path = entry.expect("an entry of espeak-ng-data").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    assert!(
        !files.is_empty(),
        "espeak-ng-data is empty: the build installed no data"
    );
    // FNV-1a over each file's name and bytes.
    let mut id: u64 = 0xcbf29ce484222325;
    let mut entries = String::new();
    for file in &files {
        let rel = file
            .strip_prefix(data)
            .expect("under espeak-ng-data")
            .to_str()
            .expect("an espeak-ng-data path is UTF-8")
            .replace('\\', "/");
        for b in rel
            .bytes()
            .chain(std::fs::read(file).expect("reading espeak-ng-data"))
        {
            id = (id ^ b as u64).wrapping_mul(0x100000001b3);
        }
        entries.push_str(&format!(
            "    ({rel:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/share/espeak-ng-data/{rel}\"))),\n"
        ));
    }
    std::fs::write(
        rs,
        format!(
            "/// An id of the embedded data's content: where espeak-rs puts it is named for it.\n\
             pub const ESPEAK_NG_DATA_ID: &str = \"{id:016x}\";\n\
             /// espeak-ng-data as built: each file's path in it and its bytes.\n\
             pub static ESPEAK_NG_DATA: &[(&str, &[u8])] = &[\n{entries}];\n"
        ),
    )
    .expect("writing espeak_ng_data.rs");
}

fn main() {
    println!("cargo:rustc-link-lib=speechPlayer");
    println!("cargo:rustc-link-lib=espeak-ng");
    println!("cargo:rustc-link-lib=ucd");
    let target = env::var("TARGET").unwrap();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let target_dir = get_cargo_target_dir().unwrap();
    let espeak_dst = out_dir.join("espeak-ng");
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("Failed to get CARGO_MANIFEST_DIR");
    let espeak_src = Path::new(&manifest_dir).join("espeak-ng");
    let build_shared_libs = false;

    let build_shared_libs = std::env::var("ESPEAK_BUILD_SHARED_LIBS")
        .map(|v| v == "1")
        .unwrap_or(build_shared_libs);
    let profile = env::var("ESPEAK_LIB_PROFILE").unwrap_or("Release".to_string());
    let static_crt = env::var("ESPEAK_STATIC_CRT")
        .map(|v| v == "1")
        .unwrap_or(false);

    debug_log!("TARGET: {}", target);
    debug_log!("CARGO_MANIFEST_DIR: {}", manifest_dir);
    debug_log!("TARGET_DIR: {}", target_dir.display());
    debug_log!("OUT_DIR: {}", out_dir.display());
    debug_log!("BUILD_SHARED: {}", build_shared_libs);

    // Prepare espeak-ng source
    if !espeak_dst.exists() {
        debug_log!("Copy {} to {}", espeak_src.display(), espeak_dst.display());
        copy_folder(&espeak_src, &espeak_dst);
    }
    // espeak-ng compiles in where it is installed (CMAKE_INSTALL_PREFIX, this OUT_DIR) as the
    // data directory it falls back to: a path that is one target directory's own, gone when that
    // target is copied to another checkout (a seeded worktree) or the binary moved. The copy
    // built here falls back to `espeak-ng-data` beside the working directory instead, and
    // espeak-rs always passes a directory found at run time (the data, embedded below).
    neutral_data_path(&espeak_dst.join("src/libespeak-ng/CMakeLists.txt"));
    // Speed up build
    env::set_var(
        "CMAKE_BUILD_PARALLEL_LEVEL",
        std::thread::available_parallelism()
            .unwrap()
            .get()
            .to_string(),
    );

    // Bindings
    // The headers are read from the sources, by paths relative to the package, not from the copy
    // of espeak-ng this script makes in OUT_DIR: bindgen tells cargo to watch every header it
    // reads, and the copy is written after cargo took the build's timestamp (so the next build
    // reran this script and recompiled everything above it) under a path that is one target
    // directory's own (so a target directory copied to another checkout reran it too).
    let bindings = bindgen::Builder::default()
        .header("wrapper.h")
        .clang_arg("-I./espeak-ng")
        .clang_arg("-I./espeak-ng/src/include")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("Failed to generate bindings");

    // Write the generated bindings to an output file
    let bindings_path = out_dir.join("bindings.rs");
    bindings
        .write_to_file(bindings_path)
        .expect("Failed to write bindings");
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=./espeak-ng");

    debug_log!("Bindings Created");

    // Build with Cmake

    let mut config = Config::new(&espeak_dst);

    config.define(
        "BUILD_SHARED_LIBS",
        if build_shared_libs { "ON" } else { "OFF" },
    );

    if cfg!(windows) {
        config.static_crt(static_crt);
    }

    if cfg!(target_os = "macos") {
        config.define("USE_LIBPCAUDIO", "OFF");
    }

    // General
    config
        .profile(&profile)
        .define("ENABLE_TESTS", "OFF")
        .define(
            "COMPILE_INTONATIONS",
            if cfg!(feature = "compile-espeak-intonations") {
                "ON"
            } else {
                "OFF"
            },
        )
        .very_verbose(std::env::var("CMAKE_VERBOSE").is_ok()) // Not verbose by default
        .always_configure(false);

    let bindings_dir = config.build();

    embed_data(
        &out_dir.join("share/espeak-ng-data"),
        &out_dir.join("espeak_ng_data.rs"),
    );

    // Search paths
    println!("cargo:rustc-link-search={}", out_dir.join("lib").display());
    println!(
        "cargo:rustc-link-search={}",
        out_dir.join("build/src/speechPlayer").display()
    );
    println!(
        "cargo:rustc-link-search={}",
        out_dir.join("build/src/ucd-tools").display()
    );
    println!("cargo:rustc-link-search={}", bindings_dir.display());

    if cfg!(windows) {
        println!(
            "cargo:rustc-link-search={}",
            out_dir.join("build/src/speechPlayer/Release").display()
        );
        println!(
            "cargo:rustc-link-search={}",
            out_dir.join("build/src/ucd-tools/Release").display()
        );
    }

    // macOS
    if cfg!(target_os = "macos") {
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=c++");
    }

    // Link libraries
    let espeak_libs_kind = if build_shared_libs { "dylib" } else { "static" };
    let espeak_libs = extract_lib_names(&out_dir, build_shared_libs);

    for lib in espeak_libs {
        debug_log!(
            "LINK {}",
            format!("cargo:rustc-link-lib={}={}", espeak_libs_kind, lib)
        );
        println!(
            "{}",
            format!("cargo:rustc-link-lib={}={}", espeak_libs_kind, lib)
        );
    }

    // Windows debug
    if cfg!(all(debug_assertions, windows)) {
        println!("cargo:rustc-link-lib=dylib=msvcrtd");
    }

    // Linux
    if cfg!(target_os = "linux") {
        println!("cargo:rustc-link-lib=dylib=stdc++");
    }

    if target.contains("apple") {
        // On (older) OSX we need to link against the clang runtime,
        // which is hidden in some non-default path.
        //
        // More details at https://github.com/alexcrichton/curl-rust/issues/279.
        if let Some(path) = macos_link_search_path() {
            println!("cargo:rustc-link-lib=clang_rt.osx");
            println!("cargo:rustc-link-search={}", path);
        }
    }

    // copy DLLs to target
    if build_shared_libs {
        let libs_assets = extract_lib_assets(&out_dir);
        for asset in libs_assets {
            let asset_clone = asset.clone();
            let filename = asset_clone.file_name().unwrap();
            let filename = filename.to_str().unwrap();
            let dst = target_dir.join(filename);
            debug_log!("HARD LINK {} TO {}", asset.display(), dst.display());
            if !dst.exists() {
                std::fs::hard_link(asset.clone(), dst).unwrap();
            }

            // Copy DLLs to examples as well
            if target_dir.join("examples").exists() {
                let dst = target_dir.join("examples").join(filename);
                debug_log!("HARD LINK {} TO {}", asset.display(), dst.display());
                if !dst.exists() {
                    std::fs::hard_link(asset.clone(), dst).unwrap();
                }
            }

            // Copy DLLs to target/profile/deps as well for tests
            let dst = target_dir.join("deps").join(filename);
            debug_log!("HARD LINK {} TO {}", asset.display(), dst.display());
            if !dst.exists() {
                std::fs::hard_link(asset.clone(), dst).unwrap();
            }
        }
    }
}
