//! Pin the build's own target profile directory into the crate so the native
//! content worker lookup can find a co-built `glass-native-content-worker`
//! regardless of where cargo places the running executable. Walking up from
//! the executable cannot cross cargo's test-artifact layout (which nests test
//! binaries under `build/<pkg>/<hash>/out/`), and an open-ended ancestor search
//! would let a writable shared directory outside the build tree supply the
//! worker. The pinned directory is the tree the build itself wrote to, which
//! is exactly the trust domain of every artifact cargo linked into the binary.

use std::path::Path;

fn main() {
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR is set for build scripts");
    // OUT_DIR nests below `<target>/<profile>/build` — as
    // `build/<pkg>-<hash>/out` in older cargo and `build/<pkg>/<hash>/out` in
    // current cargo — so the profile directory is always the parent of the
    // nearest ancestor literally named `build`, whatever the nesting depth.
    let mut cursor = Path::new(&out_dir);
    let profile_dir = loop {
        if cursor.file_name().is_some_and(|name| name == "build") {
            break cursor
                .parent()
                .expect("a profile directory always parents the build directory");
        }
        cursor = cursor
            .parent()
            .expect("OUT_DIR always nests below a build directory");
    };
    println!(
        "cargo:rustc-env=GLASS_NATIVE_WORKER_PROFILE_DIR={}",
        profile_dir.display()
    );
}
