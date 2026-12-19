use std::{collections::BTreeSet, env, fs, path::PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=kohami.rc");
    println!("cargo::rerun-if-changed=assets/brand/kohami.ico");
    embed_resource::compile("kohami.rc", embed_resource::NONE)
        .manifest_required()
        .expect("embed Kohami's Windows icon");

    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    if env::var("CARGO_CFG_TARGET_ARCH").unwrap() == "x86_64"
        && matches!(os.as_str(), "linux" | "windows")
    {
        stage_backends(os == "windows").expect("stage transcribe.cpp runtime");
    }
}

fn stage_backends(windows: bool) -> std::io::Result<()> {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let profile = out
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|n| n == "build"))
        .and_then(|dir| dir.parent())
        .expect("Cargo profile directory");
    let dirs = [
        "DEP_TRANSCRIBE_CPP_RUNTIME_DIR",
        "DEP_TRANSCRIBE_CPP_MODULE_DIR",
    ]
    .map(|key| PathBuf::from(env::var_os(key).expect(key)));
    let mut files = BTreeSet::new();
    for dir in BTreeSet::from(dirs) {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let name = path.file_name().unwrap().to_str().unwrap();
            if windows {
                // transcribe-cpp-sys stages the DLLs alongside the executable.
                if !name.ends_with(".dll") {
                    continue;
                }
                assert!(profile.join(name).is_file(), "missing {name}");
            } else {
                // CMake installs lib.so -> lib.so.ABI -> lib.so.version.
                // Keep just the SONAME, plus unversioned dlopen modules.
                if !(name.starts_with("libggml") || name.starts_with("libtranscribe"))
                    || !(name.contains(".so.") && path.is_symlink()
                        || name.ends_with(".so") && !path.is_symlink())
                {
                    continue;
                }
                // Truncating a mapped DSO invalidates the running desktop's
                // relocated pages. Publish a fresh inode, even on rebuilds.
                let staged = out.join(name);
                fs::copy(&path, &staged)?;
                fs::rename(staged, profile.join(name))?;
            }
            files.insert(name.to_owned());
        }
    }
    for required in ["transcribe", "ggml-cpu", "ggml-vulkan"] {
        assert!(
            files.iter().any(|name| name.contains(required)),
            "missing {required}"
        );
    }
    if windows {
        let entries: String = files.iter().map(|name| {
            format!("Source: \"..\\target\\release\\{name}\"; DestDir: \"{{app}}\"; Flags: ignoreversion\n")
        }).collect();
        fs::write(profile.join("transcribe.iss"), entries)
    } else {
        println!("cargo::rustc-link-arg-bin=kohami=-Wl,-rpath,$ORIGIN:$ORIGIN/../lib");
        fs::write(
            profile.join("transcribe.libs"),
            files.into_iter().collect::<Vec<_>>().join("\n") + "\n",
        )
    }
}
