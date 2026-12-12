use std::env;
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

fn main() {
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"));
    let web_dir = manifest_dir.join("../../web");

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
            .current_dir(&web_dir)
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
        .current_dir(&web_dir)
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

    let dist_index = web_dir.join("dist/index.html");
    assert!(
        dist_index.is_file(),
        "expected Vite production bundle entry at {}",
        dist_index.display()
    );
}
