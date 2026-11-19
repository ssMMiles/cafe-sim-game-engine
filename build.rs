/// Build script that generates `assets/asset_manifest.manifest` from the
/// contents of `assets/`.
///
/// One line per asset, pipe-delimited: `kind|name|asset_path`, where `kind`
/// is `mesh`, `texture` or `audio`. The whole of `assets/` is walked
/// recursively and files are classified by extension alone, so any layout
/// works (`meshes/rock/bigrock.gltf`, `cafe-sim/meshes/Bush.glb`, ...):
///
/// - **mesh**: every `.gltf`/`.glb`, as `{path}#Scene0`. A glTF that is the
///   only one in its directory is named after the directory (the
///   `meshes/rock/bigrock.gltf` + `.bin` bundle convention); otherwise it is
///   named by its file stem.
/// - **texture**: `.png`/`.jpg`/`.jpeg`.
/// - **audio**: `.ogg`/`.wav`/`.mp3`.
///
/// Skipped: [`SKIPPED`] directories (the player character, prefabs, shaders,
/// heightmaps) and dot-directories. Prefabs are deliberately *not* listed:
/// they are user-created at runtime and discovered by the `PrefabLibrary`
/// (directory scan natively, OPFS on web), so a build-time list would only
/// go stale.
///
/// The manifest is consumed at runtime by `AssetManifestLoader` so that asset
/// discovery works on platforms (e.g. Cloudflare Pages / WASM) that do not
/// support filesystem directory listing.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const ASSETS: &str = "assets";
const MANIFEST: &str = "assets/asset_manifest.manifest";
/// Pre-manifest-generalisation location; removed so no stale copy lingers.
const LEGACY_MESH_MANIFEST: &str = "assets/meshes/manifest.manifest";
/// Paths (relative to `assets/`) never listed in the manifest.
const SKIPPED: &[&str] = &["meshes/character", "prefabs", "shaders", "heightmaps"];

const MESH_EXTS: &[&str] = &["gltf", "glb"];
const TEXTURE_EXTS: &[&str] = &["png", "jpg", "jpeg"];
const AUDIO_EXTS: &[&str] = &["ogg", "wav", "mp3"];

fn main() {
    let root = Path::new(ASSETS);
    let mut lines = String::new();
    // Cargo only notices files added to a watched *directory itself*, not to
    // its sub-directories, so every scanned directory is watched.
    scan_dir(root, root, &mut lines);
    stamp_build_commit();

    // Leave an unchanged manifest alone, so its mtime only moves with content.
    let unchanged = fs::read_to_string(MANIFEST).is_ok_and(|old| old == lines);
    if !unchanged && let Err(e) = fs::write(MANIFEST, &lines) {
        println!("cargo:warning=Could not write {MANIFEST}: {e}");
        return;
    }
    let _ = fs::remove_file(LEGACY_MESH_MANIFEST);
    let count = lines.lines().count();
    println!("cargo:warning=Generated asset manifest with {count} entries");
}

/// Lists `dir`'s assets into `lines`, then recurses into its sub-directories.
fn scan_dir(root: &Path, dir: &Path, lines: &mut String) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let (dirs, files): (Vec<PathBuf>, Vec<PathBuf>) =
        sorted_entries(dir).into_iter().partition(|p| p.is_dir());

    let meshes: Vec<&PathBuf> = files.iter().filter(|p| has_ext(p, MESH_EXTS)).collect();
    let dir_named = meshes.len() == 1 && dir != root;
    for path in &files {
        let rel = relative(root, path);
        let stem = path.file_stem().unwrap().to_string_lossy();
        if has_ext(path, MESH_EXTS) {
            let name = if dir_named {
                dir.file_name().unwrap().to_string_lossy()
            } else {
                stem
            };
            lines.push_str(&format!("mesh|{name}|{rel}#Scene0\n"));
        } else if has_ext(path, TEXTURE_EXTS) {
            lines.push_str(&format!("texture|{stem}|{rel}\n"));
        } else if has_ext(path, AUDIO_EXTS) {
            lines.push_str(&format!("audio|{stem}|{rel}\n"));
        }
    }

    for sub in dirs {
        let rel = relative(root, &sub);
        let hidden = sub
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if !hidden && !SKIPPED.contains(&rel.as_str()) {
            scan_dir(root, &sub, lines);
        }
    }
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        println!("cargo:warning=Could not read {}", dir.display());
        return Vec::new();
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    paths
}

fn has_ext(path: &Path, exts: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.contains(&e.to_ascii_lowercase().as_str()))
}

/// `path` relative to `root`, with `/` separators (asset paths on every OS).
fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Expose the commit this binary was built from as `BUILD_COMMIT`, so a perf
/// snapshot records which build produced it (`gfx::system_timing`).
///
/// Several checkouts of this repo write `perf-snapshot-*.md` into their own
/// working directory with the same naming, and parallel branches of the same
/// work have near-identical system names — the hash is the only thing that
/// tells two tables apart with certainty.
///
/// Uncommitted edits are **not** reflected: the value is the HEAD commit, and
/// a dirty tree still reports it. Recording a `-dirty` marker here would be
/// worse than nothing, because this script only re-runs when one of its
/// watched paths changes, so the marker would routinely be stale in the
/// direction that misleads (saying "clean" after an edit).
fn stamp_build_commit() {
    // Re-run when HEAD moves: checkout moves HEAD, commits move the branch
    // ref it names. `git rev-parse --git-path` resolves both correctly in a
    // worktree, where HEAD is private but branch refs live in the shared git
    // dir. Only existing files are watched — cargo treats a missing watched
    // path as always stale, which rebuilt the engine on every `cargo run`.
    // A packed ref has no file of its own; `packed-refs` stands in for it.
    let head = git_path("HEAD");
    if let Some(head) = &head {
        watch_if_exists(head);
    }
    if let Some(reference) = head
        .and_then(|h| fs::read_to_string(h).ok())
        .and_then(|c| c.strip_prefix("ref:").map(|r| r.trim().to_string()))
    {
        match git_path(&reference) {
            Some(ref_file) if Path::new(&ref_file).is_file() => watch_if_exists(&ref_file),
            _ => {
                if let Some(packed) = git_path("packed-refs") {
                    watch_if_exists(&packed);
                }
            }
        }
    }

    let commit = git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=BUILD_COMMIT={commit}");
}

fn git(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn git_path(path: &str) -> Option<String> {
    git(&["rev-parse", "--git-path", path])
}

fn watch_if_exists(path: &str) {
    if Path::new(path).exists() {
        println!("cargo:rerun-if-changed={path}");
    }
}
