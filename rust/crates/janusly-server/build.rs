use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn collect_sorted(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_sorted(root, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let key = rel.to_string_lossy().replace('\\', "/");
            out.push((key, path));
        }
    }
}

fn main() {
    for key in [
        "JANUSLY_EMBED_WEB_DIST_DIR",
        "JANUSLY_BUILD_COMMIT",
        "JANUSLY_BUILD_TREE",
        "JANUSLY_BUILD_ID",
        "JANUSLY_BUILD_ARTIFACT_SHA256",
        "JANUSLY_BUILD_TIME",
    ] {
        println!("cargo:rerun-if-env-changed={key}");
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
    let dest = out_dir.join("embedded_webdist.rs");
    let mut file = fs::File::create(&dest).expect("create embedded_webdist.rs");

    let embed_dir = env::var("JANUSLY_EMBED_WEB_DIST_DIR")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    if let Some(dir) = embed_dir {
        let abs = fs::canonicalize(&dir).unwrap_or_else(|e| {
            panic!(
                "JANUSLY_EMBED_WEB_DIST_DIR={} could not be resolved: {e}",
                dir.display()
            )
        });
        assert!(
            abs.join("index.html").is_file(),
            "JANUSLY_EMBED_WEB_DIST_DIR={} is missing index.html",
            abs.display()
        );
        println!("cargo:rerun-if-changed={}", abs.display());
        collect_sorted(&abs, &abs, &mut entries);
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, path) in &entries {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }

    writeln!(file, "pub const EMBEDDED_WEB_DIST: &[(&str, &[u8])] = &[").unwrap();
    for (key, path) in &entries {
        let key_lit = serde_escape(key);
        let path_lit = serde_escape(&path.to_string_lossy());
        writeln!(file, "    (\"{key_lit}\", include_bytes!(\"{path_lit}\")),").unwrap();
    }
    writeln!(file, "];").unwrap();
}

fn serde_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out
}
