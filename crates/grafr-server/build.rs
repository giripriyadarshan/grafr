use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn emit_rerun_recursive(dir: &Path) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|de| de.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            emit_rerun_recursive(&path);
        } else {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

fn collect_dist_files(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let entries = fs::read_dir(dir).unwrap_or_else(|e| {
        panic!(
            "failed to read Studio dist directory {}: {e}",
            dir.display()
        )
    });
    let mut paths: Vec<PathBuf> = entries
        .map(|entry| {
            entry
                .unwrap_or_else(|e| {
                    panic!("failed to read directory entry in {}: {e}", dir.display())
                })
                .path()
        })
        .collect();
    paths.sort();

    for path in paths {
        if path.is_dir() {
            collect_dist_files(root, &path, out);
        } else if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            let rel = path.strip_prefix(root).unwrap_or_else(|e| {
                panic!(
                    "failed to compute relative path for {} under {}: {e}",
                    path.display(),
                    root.display()
                )
            });
            let key = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let canonical = fs::canonicalize(&path)
                .unwrap_or_else(|e| panic!("failed to canonicalize {}: {e}", path.display()));
            let abs_str = canonical
                .to_str()
                .unwrap_or_else(|| panic!("non-UTF-8 path in Studio dist: {}", canonical.display()))
                .to_owned();
            out.push((key, abs_str));
        }
    }
}

fn build_monorepo_web_bundle(web_dir: &Path) -> PathBuf {
    for rel in [
        "package.json",
        "package-lock.json",
        "tsconfig.json",
        "vite.config.ts",
        "index.html",
    ] {
        println!("cargo:rerun-if-changed={}", web_dir.join(rel).display());
    }
    emit_rerun_recursive(&web_dir.join("src"));

    let npm_bin = if cfg!(windows) { "npm.cmd" } else { "npm" };

    if !web_dir.join("node_modules").is_dir() {
        let install_subcommand = if web_dir.join("package-lock.json").is_file() {
            "ci"
        } else {
            "install"
        };
        let status = Command::new(npm_bin)
            .args([install_subcommand, "--no-audit", "--no-fund"])
            .current_dir(web_dir)
            .status()
            .unwrap_or_else(|e| {
                panic!(
                    "failed to execute `{npm_bin} {install_subcommand}` in {}: {e}",
                    web_dir.display()
                )
            });
        assert!(
            status.success(),
            "`{npm_bin} {install_subcommand}` failed in {} with status {status}",
            web_dir.display()
        );
    }

    let build_status = Command::new(npm_bin)
        .args(["run", "build"])
        .current_dir(web_dir)
        .status()
        .unwrap_or_else(|e| {
            panic!(
                "failed to execute `{npm_bin} run build` in {}: {e}",
                web_dir.display()
            )
        });
    assert!(
        build_status.success(),
        "`{npm_bin} run build` failed in {} with status {build_status}",
        web_dir.display()
    );

    let dist_dir = web_dir.join("dist");
    let dist_index = dist_dir.join("index.html");
    assert!(
        dist_index.is_file(),
        "expected Vite production bundle entry at {}",
        dist_index.display()
    );
    dist_dir
}

fn resolve_studio_dist_dir(manifest_dir: &Path) -> PathBuf {
    if let Some(override_dir) = env::var_os("GRAFR_STUDIO_DIST_DIR")
        && !override_dir.is_empty()
    {
        let dist_dir = PathBuf::from(override_dir);
        let dist_index = dist_dir.join("index.html");
        assert!(
            dist_index.is_file(),
            "GRAFR_STUDIO_DIST_DIR ({}) must contain index.html (missing {})",
            dist_dir.display(),
            dist_index.display()
        );
        return dist_dir;
    }

    let web_dir = manifest_dir.join("../../web");
    let workspace_manifest = manifest_dir.join("../../Cargo.toml");
    if web_dir.join("package.json").is_file() && workspace_manifest.is_file() {
        return build_monorepo_web_bundle(&web_dir);
    }

    let bundled_dist_dir = manifest_dir.join("web-dist");
    if bundled_dist_dir.join("index.html").is_file() {
        return bundled_dist_dir;
    }

    panic!(
        "could not locate built Visual Graph Studio assets: stage `web/dist` into `{}` before packaging, or set GRAFR_STUDIO_DIST_DIR",
        bundled_dist_dir.display()
    );
}

fn main() {
    println!("cargo:rerun-if-env-changed=GRAFR_STUDIO_DIST_DIR");

    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR must be set"));

    let dist_dir = resolve_studio_dist_dir(&manifest_dir);

    let mut assets = Vec::new();
    collect_dist_files(&dist_dir, &dist_dir, &mut assets);
    assets.sort_by(|a, b| a.0.cmp(&b.0));

    assert!(
        assets.iter().any(|(key, _)| key == "index.html"),
        "expected `index.html` inside Studio dist directory {}",
        dist_dir.display()
    );

    let mut generated = String::new();
    generated.push_str("static EMBEDDED_STUDIO_ASSETS: &[(&str, &[u8])] = &[\n");
    for (key, abs_str) in &assets {
        writeln!(generated, "    ({key:?}, include_bytes!({abs_str:?})),")
            .expect("write generated asset entry");
    }
    generated.push_str("];\n\n");
    generated.push_str(
        "fn lookup_embedded_studio_asset(path: &str) -> Option<&'static [u8]> {\n\
         \x20   let idx = EMBEDDED_STUDIO_ASSETS\n\
         \x20       .binary_search_by_key(&path, |entry| entry.0)\n\
         \x20       .ok()?;\n\
         \x20   Some(EMBEDDED_STUDIO_ASSETS[idx].1)\n\
         }\n",
    );

    let out_file = out_dir.join("embedded_studio.rs");
    fs::write(&out_file, generated)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", out_file.display()));
}
