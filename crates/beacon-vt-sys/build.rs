//! Builds (if needed) and links the vendored libghostty-vt static library.
//!
//! Layout expected under `vendor/libghostty-vt/`:
//!   libghostty-vt-<V>/        source tarball, unpacked
//!   libghostty-vt-<V>-deps/   dependency tarball, unpacked
//!   install/<zig-target>/     build output (created here), with the
//!                             version it was built from in `beacon-vt-version`
//!
//! Set `BEACON_GHOSTTY_VT_PREFIX` to use a prebuilt install tree instead.

use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

const VT_VERSION: &str = "1.0.2";

fn zig_target(rust_target: &str) -> &'static str {
    match rust_target {
        // The MSVC ABI for MSVC builds: the GNU one gives compiler_rt
        // COMDAT sections Microsoft's linker rejects (LNK1143).
        "x86_64-pc-windows-msvc" => "x86_64-windows-msvc",
        "x86_64-pc-windows-gnu" => "x86_64-windows-gnu",
        "aarch64-pc-windows-msvc" => "aarch64-windows-msvc",
        "x86_64-unknown-linux-gnu" => "x86_64-linux-gnu",
        "aarch64-unknown-linux-gnu" => "aarch64-linux-gnu",
        "x86_64-unknown-linux-musl" => "x86_64-linux-musl",
        "aarch64-unknown-linux-musl" => "aarch64-linux-musl",
        "x86_64-apple-darwin" => "x86_64-macos",
        "aarch64-apple-darwin" => "aarch64-macos",
        other => panic!("beacon-vt-sys: unsupported target {other}"),
    }
}

/// Whether the library in `prefix` was built from `version`: by the
/// stamp left beside it, or, for a tree from before there were stamps,
/// by the version its own pkg-config files name, which is then stamped
/// so that nobody builds again for nothing.
fn built_as(prefix: &Path, stamp: &Path, version: &str) -> bool {
    if let Ok(found) = std::fs::read_to_string(stamp) {
        return found.trim() == version;
    }
    let Ok(files) = std::fs::read_dir(prefix.join("lib").join("pkgconfig")) else { return false };
    let mut named = files.flatten().filter_map(|f| std::fs::read_to_string(f.path()).ok()).map(|text| text.lines().any(|line| line.strip_prefix("Version:").is_some_and(|v| v.trim() == version)));
    // Every file there has to agree, and there has to be one.
    let same = named.next() == Some(true) && named.all(|same| same);
    same && std::fs::write(stamp, version).is_ok()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=BEACON_GHOSTTY_VT_PREFIX");
    println!("cargo:rerun-if-env-changed=ZIG");

    let target = env::var("TARGET").unwrap();
    let windows = target.contains("windows");
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    // Without `..` in it: Zig runs a program from inside the dependencies,
    // and Windows refuses to when the path to it passes 260 characters.
    let root = manifest.ancestors().nth(2).expect("the crate is two levels below the workspace");
    let vendor = root.join("vendor").join("libghostty-vt");

    let prefix = match env::var_os("BEACON_GHOSTTY_VT_PREFIX") {
        Some(p) => PathBuf::from(p),
        None => {
            let zt = zig_target(&target);
            let prefix = vendor.join("install").join(zt);
            let lib = prefix.join("lib").join(if windows {
                "ghostty-vt-static.lib"
            } else {
                "libghostty-vt.a"
            });
            // The prefix has no version in its name, so what it holds says
            // which one it is: built again when that is not this one.
            let stamp = prefix.join("beacon-vt-version");
            println!("cargo:rerun-if-changed={}", stamp.display());
            if !lib.exists() || !built_as(&prefix, &stamp, VT_VERSION) {
                let src = vendor.join(format!("libghostty-vt-{VT_VERSION}"));
                let deps = vendor.join(format!("libghostty-vt-{VT_VERSION}-deps"));
                assert!(
                    src.join("build.zig").exists(),
                    "libghostty-vt source not found at {}; unpack the release tarballs there",
                    src.display()
                );
                let zig = env::var("ZIG").unwrap_or_else(|_| "zig".into());
                let status = Command::new(&zig)
                    .current_dir(&src)
                    .arg("build")
                    .arg("--prefix")
                    .arg(&prefix)
                    .arg("--system")
                    .arg(&deps)
                    .arg("-Doptimize=ReleaseFast")
                    // Its version, said outright: otherwise its build asks
                    // git, finds Beacon's checkout around it, and refuses a
                    // Beacon release tag as one of its own.
                    .arg(format!("-Dversion-string={VT_VERSION}"))
                    .arg("-Dcpu=baseline")
                    .arg(format!("-Dtarget={zt}"))
                    .status()
                    .unwrap_or_else(|e| panic!("failed to run `{zig}` (Zig 0.17.x required): {e}"));
                assert!(status.success(), "zig build of libghostty-vt failed");
                std::fs::write(&stamp, VT_VERSION).unwrap_or_else(|e| panic!("write {}: {e}", stamp.display()));
            }
            prefix
        }
    };

    // The install tree holds the shared library beside the static one,
    // and Apple's linker takes the shared one when it finds both, which
    // nothing then finds when the program starts. So there the static
    // library is linked from a directory that holds it alone.
    let lib_dir = if target.contains("apple") {
        let alone = PathBuf::from(env::var("OUT_DIR").unwrap()).join("ghostty-vt-static");
        std::fs::create_dir_all(&alone).expect("create the directory for the static library");
        let from = prefix.join("lib").join("libghostty-vt.a");
        std::fs::copy(&from, alone.join("libghostty-vt.a")).unwrap_or_else(|e| panic!("copy {}: {e}", from.display()));
        println!("cargo:rerun-if-changed={}", from.display());
        alone
    } else {
        prefix.join("lib")
    };
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!(
        "cargo:rustc-link-lib=static={}",
        if windows { "ghostty-vt-static" } else { "ghostty-vt" }
    );
    println!("cargo:include={}", prefix.join("include").display());

    #[cfg(feature = "regen")]
    {
        let header = prefix.join("include/ghostty/vt.h");
        let out = manifest.join("src/bindings.rs");
        bindgen::Builder::default()
            .header(header.to_str().unwrap())
            .clang_arg(format!("-I{}", prefix.join("include").display()))
            .clang_arg("-DGHOSTTY_STATIC")
            .allowlist_function("ghostty_.*")
            .allowlist_type("Ghostty.*")
            .allowlist_var("GHOSTTY_.*")
            .prepend_enum_name(false)
            .derive_default(true)
            .layout_tests(false)
            .generate_comments(false)
            .use_core()
            .generate()
            .expect("bindgen failed")
            .write_to_file(&out)
            .expect("writing bindings.rs failed");
    }
}
