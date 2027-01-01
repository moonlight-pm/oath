//! An output as a release (R38): the bundle a machine's `oath update`
//! fetches (`out/<id>/update.tar`) and the release that says what it is
//! (`out/<id>.json`), signed with this build host's key
//! (`~/.config/oath/sign_ed25519`, `ssh-keygen -Y sign`), then
//! `out/<profile>.json`, the newest for its profile.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use oath_core::update::{self as up, Bundle, Release, ReleasePack};
use serde_json::Value;

use crate::output::Output;
use crate::util::run_out;

/// The signing key: `$OATH_SIGN_KEY`, else `sign_ed25519` beside
/// `origin.env`.
pub fn sign_key() -> PathBuf {
    oath_core::origin::sign_key()
}

/// This host's public signing key (`ssh-ed25519 AAAA… name`).
pub fn public_key() -> Result<String> {
    Ok(oath_core::origin::public_key()?)
}

/// A release made in a directory: `update.tar`, `release.json` and its
/// `.sig`.
pub struct Made {
    pub output: String,
    pub profile: String,
    pub bundle: PathBuf,
    pub release: PathBuf,
    pub sig: PathBuf,
}

impl Made {
    /// `(key, file)` in upload order: the profile's newest goes last.
    pub fn files(&self) -> Vec<(String, PathBuf)> {
        let sig = |k: String| format!("{k}.sig");
        let (id, name) = (up::release_key(&self.output), up::release_key(&self.profile));
        vec![
            (up::bundle_key(&self.output), self.bundle.clone()),
            (sig(id.clone()), self.sig.clone()),
            (id, self.release.clone()),
            (sig(name.clone()), self.sig.clone()),
            (name, self.release.clone()),
        ]
    }
}

/// Bundle, release and signature for output `o`, in `dir`.
pub fn make(o: &Output, dir: &Path) -> Result<Made> {
    let manifest: Value = serde_json::from_slice(&fs::read(o.file("manifest.json"))?)?;
    let profile = manifest["profile"].as_str().context("the manifest names no profile")?;
    let key = sign_key();
    let public = public_key()?;
    fs::create_dir_all(dir)?;
    let bundle = dir.join("update.tar");
    write_bundle(o, &bundle)?;
    let bytes = fs::read(&bundle)?;
    let release = Release {
        output: o.id.clone(),
        profile: profile.to_string(),
        published: oath_core::now_rfc3339(),
        committed: committed(&manifest),
        bundle: Bundle { hash: oath_core::file_hash(&bytes), size: bytes.len() as u64 },
        init: oath_core::file_hash(&fs::read(o.file("stage/lib/oath/init"))?),
        pinned: pinned(&manifest),
        commit: commit(&manifest),
        pins: pins(o)?,
        seed: up::seed_ids(&o.dir).map_err(|e| anyhow::anyhow!("{e}"))?,
        kernel: kernel(&manifest),
        firmware: firmware(&manifest),
        repo: repo(),
        packs: packs(o, &manifest)?,
    };
    let path = dir.join("release.json");
    let mut text = serde_json::to_string_pretty(&release)?;
    text.push('\n');
    fs::write(&path, &text)?;
    let sig = dir.join("release.json.sig");
    let _ = fs::remove_file(&sig);
    run_out(
        Command::new("ssh-keygen")
            .args(["-Y", "sign", "-q", "-n", up::NAMESPACE, "-f"])
            .arg(&key)
            .arg(&path),
    )
    .context("ssh-keygen -Y sign")?;
    // The signature a machine will check, checked here first.
    let who = oath_core::sshsig::verify(
        text.as_bytes(),
        &fs::read_to_string(&sig)?,
        up::NAMESPACE,
        &[public],
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "release {} ({profile}, {:.1} MB bundle) signed by {who}",
        o.id,
        bytes.len() as f64 / 1e6
    );
    Ok(Made { output: o.id.clone(), profile: profile.to_string(), bundle, release: path, sig })
}

/// When the commit pkg:oath in `manifest` was built from was made (RFC
/// 3339, UTC), as this checkout's git knows it: the order of outputs
/// (`oath_core::update::newer`). None when git does not have the commit.
pub(crate) fn committed(manifest: &Value) -> Option<String> {
    let commit = manifest["packs"]["oath"]["commit"].as_str()?.trim_end_matches("-dirty");
    commit_time(commit)
}

/// When `commit` was made (RFC 3339, UTC), as this checkout's git knows it.
pub(crate) fn commit_time(commit: &str) -> Option<String> {
    let out = run_out(
        Command::new("git")
            .arg("-C")
            .arg(crate::util::repo_root())
            .args(["show", "-s", "--format=%ct", commit]),
    )
    .ok()?;
    let secs: i64 = out.trim().parse().ok()?;
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// R47: a release goes to the origin only from a clean `master` that is
/// `origin/master` after a fetch, and only an output built from a clean
/// tree at a commit master has. No override: commit, push, build again.
pub fn require_master(repo: &Path, output: Option<&Output>) -> Result<()> {
    let git = |args: &[&str]| run_out(Command::new("git").arg("-C").arg(repo).args(args));
    let changed = git(&["status", "--porcelain"])?;
    if !changed.is_empty() {
        let first: Vec<&str> = changed.lines().take(5).collect();
        bail!(
            "this tree has changes not committed ({}{}); a release is published only from a \
             clean master (R47)",
            first.join(", "),
            if changed.lines().count() > 5 { ", …" } else { "" }
        );
    }
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"])?;
    if branch != "master" {
        bail!("HEAD is {branch}, not master: a release is published only from master (R47)");
    }
    git(&["fetch", "--quiet", "origin", "master"]).context("git fetch origin master")?;
    let (head, theirs) = (git(&["rev-parse", "HEAD"])?, git(&["rev-parse", "origin/master"])?);
    if head != theirs {
        bail!(
            "master is {}, origin/master {}: push or pull first; a release is published only \
             from the master origin has (R47)",
            &head[..12],
            &theirs[..theirs.len().min(12)]
        );
    }
    let Some(o) = output else { return Ok(()) };
    let manifest: Value = serde_json::from_slice(&fs::read(o.file("manifest.json"))?)?;
    let Some(built) = commit(&manifest) else {
        let c = manifest["commit"].as_str().or(manifest["packs"]["oath"]["commit"].as_str());
        bail!(
            "output {} was built from {}: not a clean commit; `cargo make build` it again from \
             this master, then check it (R47)",
            o.id,
            c.unwrap_or("an unrecorded commit")
        );
    };
    if git(&["merge-base", "--is-ancestor", &built, "HEAD"]).is_err() {
        bail!("output {} was built from {}, which master does not have (R47)", o.id, &built[..12]);
    }
    Ok(())
}

/// The commit `manifest`'s output was built from, when its tree was clean:
/// the tree's (`commit`, since R47), else pkg:oath's.
pub(crate) fn commit(manifest: &Value) -> Option<String> {
    let c = manifest["commit"].as_str().or_else(|| manifest["packs"]["oath"]["commit"].as_str())?;
    (c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit())).then(|| c.to_string())
}

/// Every package the output's seed pins, by name: a machine that runs
/// another pin runs an overlay (R47).
pub(crate) fn pins(o: &Output) -> Result<BTreeMap<String, String>> {
    let out = up::Output::read(&o.dir).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(out.pins.into_iter().map(|(n, h, _)| (n, h)).collect())
}

/// The tree of the kernel `manifest`'s output boots.
pub(crate) fn kernel(manifest: &Value) -> Option<String> {
    manifest["packs"]["linux"]["hash"].as_str().map(String::from)
}

/// The firmware it boots with: `pkg:firmware`'s hash, from the manifest.
pub(crate) fn firmware(manifest: &Value) -> Option<String> {
    manifest["packs"]["firmware"]["hash"].as_str().map(String::from)
}

/// What a release says of each package beside its pin: its version and
/// size, and where it came from: the plan that built it here, or the
/// `source` of a pack built elsewhere.
pub(crate) fn packs(o: &Output, manifest: &Value) -> Result<BTreeMap<String, ReleasePack>> {
    let root = crate::util::repo_root();
    let lock = crate::pkgs::read_lock(&root)?;
    let cache = crate::pack::host_store_cache(&root);
    let out = up::Output::read(&o.dir).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut packs = BTreeMap::new();
    for (name, hash, doc) in out.pins {
        let tree = [o.file("stage/oath/store/pkg"), cache.join("pkg")]
            .into_iter()
            .map(|d| d.join(&name).join(&hash))
            .find(|t| t.is_dir());
        let made = &manifest["packs"][&name];
        let locked = lock.get(&name).filter(|e| e.product == hash);
        let field = |k: &str, of_lock: Option<&String>| {
            made[k].as_str().map(String::from).or(of_lock.cloned()).unwrap_or_default()
        };
        let mut version = field("version", locked.map(|e| &e.version));
        if version.is_empty() {
            version = tree
                .as_deref()
                .and_then(oath_core::read_components)
                .and_then(|c| oath_core::own_version(&c, &name))
                .unwrap_or_default();
        }
        let pack = ReleasePack {
            version,
            size: tree
                .as_deref()
                .map(oath_core::tree_size)
                .transpose()
                .map_err(|e| anyhow::anyhow!("pkg:{name}: {e}"))?,
            plan: field("plan", locked.map(|e| &e.plan)),
            source: doc.get("source").filter(|s| !s.is_null()).cloned(),
        };
        packs.insert(name, pack);
    }
    Ok(packs)
}

/// This checkout's `origin` as `https://<host>/<owner>/<name>`, the shape
/// `pkg.source.repo` has.
pub(crate) fn repo() -> Option<String> {
    let url = run_out(
        Command::new("git")
            .arg("-C")
            .arg(crate::util::repo_root())
            .args(["remote", "get-url", "origin"]),
    )
    .ok()?;
    repo_url(&url)
}

fn repo_url(url: &str) -> Option<String> {
    let u = url.trim().trim_end_matches('/').trim_end_matches(".git");
    if let Some((host, path)) = u.strip_prefix("git@").and_then(|r| r.split_once(':')) {
        return Some(format!("https://{host}/{path}"));
    }
    if let Some(rest) = u.strip_prefix("ssh://git@") {
        return Some(format!("https://{rest}"));
    }
    u.starts_with("https://").then(|| u.to_string())
}

/// The output's pins of the packs it pins from elsewhere (R28).
pub(crate) fn pinned(manifest: &Value) -> BTreeMap<String, String> {
    manifest["pinned"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| {
            let n = n.as_str()?;
            Some((n.to_string(), manifest["packs"][n]["hash"].as_str()?.to_string()))
        })
        .collect()
}

/// The bundle: the manifest, the boot files, the seed's objects (desired
/// and meta only) and plans, and the image's own files, as a tar with no
/// times or owners, so the same output makes the same file.
fn write_bundle(o: &Output, dest: &Path) -> Result<()> {
    let mut list =
        vec!["manifest.json".to_string(), up::KERNEL.into(), up::INITRD.into(), up::EFI.into()];
    if o.file("stage/oath/store/plan").is_dir() {
        list.push("stage/oath/store/plan".into());
    }
    let objects = o.file("stage/oath/objects");
    for kind in fs::read_dir(&objects)? {
        let kind = kind?;
        if !kind.path().is_dir() {
            continue;
        }
        for obj in fs::read_dir(kind.path())? {
            let obj = obj?;
            for f in ["desired.json", "meta.json"] {
                let p = obj.path().join(f);
                if p.is_file() {
                    list.push(p.strip_prefix(&o.dir)?.display().to_string());
                }
            }
        }
    }
    for f in up::ROOT_FILES {
        if o.dir.join("stage").join(f).symlink_metadata().is_ok() {
            list.push(format!("stage/{f}"));
        }
    }
    list.sort();
    let names = dest.with_extension("list");
    fs::write(&names, list.join("\n") + "\n")?;
    run_out(
        Command::new("tar")
            .args(["--sort=name", "--mtime=@0", "--owner=0", "--group=0", "--numeric-owner"])
            .args(["--format=gnu", "-cf"])
            .arg(dest)
            .arg("-C")
            .arg(&o.dir)
            .arg("-T")
            .arg(&names),
    )
    .context("tar the bundle")?;
    let _ = fs::remove_file(&names);
    Ok(())
}

/// The packs output `o` ships in its root filesystem, as origin keys: a
/// machine fetches each one it lacks.
pub fn pack_keys(o: &Output) -> Result<BTreeSet<String>> {
    let manifest: Value = serde_json::from_slice(&fs::read(o.file("manifest.json"))?)?;
    Ok(manifest["packs"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, p)| p["ships_in"].as_array().is_some_and(|s| s.contains(&"rootfs".into())))
        .filter_map(|(n, p)| Some(format!("pkg/{n}/{}.tar", p["hash"].as_str()?)))
        .collect())
}

/// Validate output `o`'s check stamp and pack availability, then prepare its
/// signed release bundle locally (zero origin writes). Returns `Ok(None)` when
/// the output is already on the origin.
pub fn prepare_publish(
    o: &Output,
    tmp: &Path,
    there: impl Fn(&str) -> bool,
) -> Result<Option<Made>> {
    crate::check::require_checked(&o.dir)?;
    if there(&up::release_key(&o.id)) {
        return Ok(None);
    }
    let mut missing = Vec::new();
    for key in pack_keys(o)? {
        if !there(&key) {
            missing.push(key);
        }
    }
    if !missing.is_empty() {
        bail!(
            "output {} ships packs the origin does not have, so a machine could not fetch \
             them:\n  {}\n(a pack pinned from elsewhere is its owner's to publish)",
            o.id,
            missing.join("\n  ")
        );
    }
    Ok(Some(make(o, tmp)?))
}

/// Upload or write a release prepared by [`prepare_publish`].
pub fn write_prepared(made: &Made, dest: Option<&Path>) -> Result<()> {
    let origin = match dest {
        None => Some(crate::origin::Origin::from_env()?),
        Some(_) => None,
    };
    for (key, file) in made.files() {
        match (&origin, dest) {
            (Some(origin), _) => origin.put(&key, &file)?,
            (None, Some(d)) => {
                let to = d.join(&key);
                fs::create_dir_all(to.parent().context("parent")?)?;
                fs::copy(&file, &to).with_context(|| format!("write {}", to.display()))?;
            }
            (None, None) => unreachable!(),
        }
        println!("put {key}");
    }
    println!("output {} is the newest for {}", made.output, made.profile);
    Ok(())
}

/// Publish output `o`'s release after its packs, to the default origin or
/// into `dest`. An output already there stays as it is (its release keeps
/// its time), and the profile's newest does not move back to it.
#[allow(dead_code)]
pub fn publish(o: &Output, dest: Option<&Path>, tmp: &Path) -> Result<()> {
    let origin = match dest {
        None => Some(crate::origin::Origin::from_env()?),
        Some(_) => None,
    };
    let keys = match &origin {
        Some(origin) => origin.keys()?,
        None => BTreeSet::new(),
    };
    let there = |key: &str| keys.contains(key) || dest.is_some_and(|d| d.join(key).is_file());
    match prepare_publish(o, tmp, there)? {
        Some(made) => write_prepared(&made, dest),
        None => {
            println!("output {} is already published", o.id);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        run_out(
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(["-c", "init.defaultBranch=master"])
                .args(args),
        )
        .unwrap()
    }

    fn output(dir: &Path, commit: &str) -> Output {
        let o = dir.join("out");
        fs::create_dir_all(&o).unwrap();
        fs::write(o.join("manifest.json"), serde_json::json!({ "commit": commit }).to_string())
            .unwrap();
        Output { id: "0123456789ab".into(), dir: o }
    }

    #[test]
    fn a_release_comes_only_from_a_clean_master_origin_has() {
        let d = tempfile::tempdir().unwrap();
        let (bare, repo) = (d.path().join("origin.git"), d.path().join("repo"));
        git(d.path(), &["init", "-q", "--bare", bare.to_str().unwrap()]);
        git(d.path(), &["init", "-q", repo.to_str().unwrap()]);
        git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        fs::write(repo.join("a"), "1").unwrap();
        git(&repo, &["add", "a"]);
        git(&repo, &["commit", "-qm", "one"]);
        git(&repo, &["push", "-q", "origin", "master"]);
        let one = git(&repo, &["rev-parse", "HEAD"]);
        let err = |o: Option<&Output>| require_master(&repo, o).unwrap_err().to_string();
        require_master(&repo, None).unwrap();
        require_master(&repo, Some(&output(d.path(), &one))).unwrap();
        // A dirty build, or one of a commit master lacks.
        let dirty = output(d.path(), &format!("{one}-dirty"));
        assert!(err(Some(&dirty)).contains("not a clean commit"));
        assert!(err(Some(&output(d.path(), &"f".repeat(40)))).contains("master does not have"));
        // A change not committed.
        fs::write(repo.join("a"), "2").unwrap();
        assert!(err(None).contains("changes not committed"));
        // Committed, not pushed.
        git(&repo, &["commit", "-qam", "two"]);
        assert!(err(None).contains("push or pull first"));
        git(&repo, &["push", "-q", "origin", "master"]);
        require_master(&repo, Some(&output(d.path(), &one))).unwrap();
        // Another branch.
        git(&repo, &["checkout", "-qb", "next"]);
        assert!(err(None).contains("not master"));
    }
}
