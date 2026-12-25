//! Central git-repo sync for hoppr's config file.
//!
//! While sync is configured, the tracked file in the local clone is the
//! shared inventory: hoppr reads the categories from it and the editor saves
//! them to it. An edit stays an uncommitted change in the clone until it is
//! pushed; a pull moves the clone to the remote tip and merges the edit back
//! on top. The categories in the local config file are not used meanwhile.
//!
//! libgit2 is used (via the `git2` crate, vendored libgit2 + openssl) so we
//! don't depend on the system `git` binary at runtime.

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context, Result, anyhow};
use git2::{Commit, Cred, FetchOptions, PushOptions, RemoteCallbacks, Repository, Signature, Tree};

use crate::config::{Inventory, SyncConfig, default_sync_local};

#[derive(Debug, Clone)]
pub struct SyncContext {
    pub repo_url: String,
    pub branch: String,
    pub file_in_repo: String,
    pub local_clone: PathBuf,
    pub auto_pull: bool,
}

impl SyncContext {
    pub fn from(sync: &SyncConfig) -> Option<Self> {
        let repo_url = sync.repo.clone()?;
        let file_in_repo = sync
            .path
            .clone()
            .filter(|p| stays_in_clone(p))
            .map(|p| without_current_dir(&p))
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "config.yaml".into());
        Some(Self {
            repo_url,
            branch: sync.branch.clone().unwrap_or_else(|| "main".into()),
            file_in_repo,
            local_clone: sync
                .local
                .as_deref()
                .map_or_else(default_sync_local, expand_path),
            auto_pull: sync.auto_pull.unwrap_or(true),
        })
    }

    pub fn tracked_path(&self) -> PathBuf {
        self.local_clone.join(&self.file_in_repo)
    }

    /// Repo URL with any userinfo (`user:token@`) stripped — safe to use in
    /// error messages and logs.
    pub fn safe_url(&self) -> String {
        redact_url(&self.repo_url)
    }
}

/// False for paths with `..` and for absolute ones, which would replace the
/// clone directory when joined to it.
fn stays_in_clone(path: &str) -> bool {
    use std::path::Component;
    Path::new(path)
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Drop `.` segments: git knows the file as `config.yaml` only, and would
/// report `./config.yaml` as missing from the repo.
fn without_current_dir(path: &str) -> String {
    path.split('/')
        .filter(|segment| *segment != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Strip embedded credentials from a `scheme://` URL so secrets aren't
/// echoed in error messages. For http(s) the whole userinfo goes, because a
/// lone `token@` is itself the secret. For every other scheme (`ssh://`,
/// `git://`, …) only `:password` is dropped: the user name selects the
/// account and is not a secret. scp-style `git@host:path` carries no
/// password and is left intact.
///
/// Userinfo only exists inside the authority, which ends at the first `/`,
/// `?` or `#`; an `@` further along belongs to the path or query.
pub fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let is_scheme = !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !is_scheme {
        return url.to_string();
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let Some(at) = rest[..authority_end].rfind('@') else {
        return url.to_string();
    };
    let after_userinfo = &rest[at + 1..];
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        return format!("{scheme}://{after_userinfo}");
    }
    match rest[..at].split_once(':') {
        Some((user, _)) if !user.is_empty() => format!("{scheme}://{user}@{after_userinfo}"),
        Some(_) => format!("{scheme}://{after_userinfo}"),
        None => url.to_string(),
    }
}

fn expand_path(input: &str) -> PathBuf {
    if let Some(rest) = input.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with(std::path::is_separator))
        && let Some(dirs) = directories::UserDirs::new()
    {
        return dirs
            .home_dir()
            .join(rest.trim_start_matches(std::path::is_separator));
    }
    PathBuf::from(input)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStatus {
    Disabled,
    UpToDate,
    Pulled,
    PulledWithChanges,
    Skipped,
    Failed,
}

/// One way of answering libgit2's credential request, in the order they are
/// tried.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AuthAttempt {
    Agent,
    KeyFile(PathBuf),
    EnvToken,
    CredentialHelper,
    Default,
}

/// Everything worth offering for `allowed`, most preferred first: SSH agent,
/// each private key file, the `HOPPR_GIT_*` token, the OS credential helper.
fn auth_plan(
    allowed: git2::CredentialType,
    key_files: &[PathBuf],
    env_token_set: bool,
) -> Vec<AuthAttempt> {
    let mut plan = Vec::new();
    if allowed.contains(git2::CredentialType::SSH_KEY) {
        plan.push(AuthAttempt::Agent);
        plan.extend(key_files.iter().cloned().map(AuthAttempt::KeyFile));
    }
    if allowed.contains(git2::CredentialType::USER_PASS_PLAINTEXT) {
        if env_token_set {
            plan.push(AuthAttempt::EnvToken);
        }
        plan.push(AuthAttempt::CredentialHelper);
    }
    if allowed.contains(git2::CredentialType::DEFAULT) {
        plan.push(AuthAttempt::Default);
    }
    plan
}

/// Walks the [`auth_plan`] across repeated credential requests.
///
/// libgit2 calls the credentials callback again each time the server rejects
/// what it was given, and keeps doing so for as long as it receives something
/// new. Handing out each attempt at most once is what lets a later source get
/// its turn after an earlier one fails (no agent running, key not authorised)
/// and what ends the exchange once the plan is used up.
#[derive(Debug, Default)]
struct AuthSequence {
    offered: Vec<AuthAttempt>,
}

impl AuthSequence {
    /// The allowed types can change between requests, so the plan is rebuilt
    /// each time and matched against what was already offered rather than
    /// indexed by a counter.
    fn next(
        &mut self,
        allowed: git2::CredentialType,
        key_files: &[PathBuf],
        env_token_set: bool,
    ) -> Option<AuthAttempt> {
        let attempt = auth_plan(allowed, key_files, env_token_set)
            .into_iter()
            .find(|attempt| !self.offered.contains(attempt))?;
        self.offered.push(attempt.clone());
        Some(attempt)
    }
}

/// Build a fresh set of `RemoteCallbacks` wired to our credentials
/// helper.
///
/// SSH is a two-round flow: libgit2 first asks for the *username*
/// (separate from the credential), then for the actual key. USERNAME
/// requests are idempotent — libgit2 may legitimately ask for it more
/// than once across a single operation (e.g. `test_connection` on some
/// libssh2 builds), so we just keep answering. Every further request
/// means the previous answer was rejected and moves one step along the
/// [`AuthSequence`]; when it runs dry we bail out instead of spinning
/// forever.
fn make_auth_callbacks() -> RemoteCallbacks<'static> {
    let mut callbacks = RemoteCallbacks::new();
    let mut sequence = AuthSequence::default();
    let mut key_files: Option<Vec<PathBuf>> = None;
    callbacks.credentials(move |url, user, allowed| {
        if allowed.contains(git2::CredentialType::USERNAME) {
            return Cred::username(user.unwrap_or("git"));
        }
        let key_files = key_files.get_or_insert_with(default_key_files);
        while let Some(attempt) = sequence.next(allowed, key_files, env_token().is_some()) {
            if let Ok(cred) = build_credential(&attempt, url, user) {
                return Ok(cred);
            }
        }
        Err(git2::Error::from_str(if sequence.offered.is_empty() {
            "no suitable credentials available"
        } else {
            "every available credential was rejected"
        }))
    });
    // Explicit passthrough: defer to libgit2's defaults (known_hosts for
    // SSH, system CA roots for HTTPS). Without this, some libgit2 builds
    // skip the host check entirely for SSH detached remotes, which would
    // make the test button report success against unreachable hosts.
    callbacks
        .certificate_check(|_cert, _host| Ok(git2::CertificateCheckStatus::CertificatePassthrough));
    callbacks
}

impl SyncStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "sync off",
            Self::UpToDate => "sync ok",
            Self::Pulled => "pulled",
            Self::PulledWithChanges => "pulled +",
            Self::Skipped => "sync skipped",
            Self::Failed => "sync error",
        }
    }
}

/// Bound how long libgit2 waits for a git server. Without this an unreachable
/// server blocks every start until the OS gives up, or forever.
pub fn limit_network_waits() {
    const CONNECT_MS: i32 = 5_000;
    const RESPONSE_MS: i32 = 10_000;
    // SAFETY: called once from `main` before any other libgit2 use and
    // before any thread exists, as both functions require.
    unsafe {
        let _ = git2::opts::set_server_connect_timeout_in_milliseconds(CONNECT_MS);
        let _ = git2::opts::set_server_timeout_in_milliseconds(RESPONSE_MS);
    }
}

/// Probe the configured remote without writing anything to disk.
///
/// Uses libgit2's `ls_remote` against an in-memory remote so the same
/// credential callbacks are exercised that a real clone or pull would
/// hit. Useful from the settings editor as a "test connection" button.
pub fn test_connection(repo_url: &str) -> Result<()> {
    let mut remote = git2::Remote::create_detached(repo_url)
        .with_context(|| format!("invalid repo URL: {}", redact_url(repo_url)))?;
    remote
        .connect_auth(git2::Direction::Fetch, Some(make_auth_callbacks()), None)
        .with_context(|| format!("failed to reach {}", redact_url(repo_url)))?;
    // Force a ref listing — for SSH transports this is what actually
    // exercises authentication end-to-end; without it some libgit2 builds
    // would report the connect as successful even when auth would later
    // fail on a real fetch/push.
    let _ = remote.list().with_context(|| {
        format!(
            "connected but could not list refs on {}",
            redact_url(repo_url)
        )
    })?;
    remote.disconnect().ok();
    Ok(())
}

/// Clone the configured repo if missing, otherwise pull.
pub fn ensure_repo(ctx: &SyncContext) -> Result<SyncStatus> {
    let needs_clone = match local_clone_state(&ctx.local_clone) {
        LocalCloneState::Absent => true,
        LocalCloneState::ValidRepo => false,
        LocalCloneState::SafelyReplaceable => {
            // Most often the residue of a failed first-time clone — wipe
            // and try again so the user doesn't have to drop to a shell.
            fs::remove_dir_all(&ctx.local_clone).with_context(|| {
                format!(
                    "failed to clean up partial clone at {}",
                    ctx.local_clone.display()
                )
            })?;
            true
        }
        LocalCloneState::OccupiedNonRepo => {
            return Err(anyhow!(
                "{} exists but is not a git repository, and is not empty — refusing to clobber. \
                 Remove the directory manually or point sync.local at a different path.",
                ctx.local_clone.display()
            ));
        }
    };

    if needs_clone {
        fs::create_dir_all(&ctx.local_clone)
            .with_context(|| format!("failed to create sync dir: {}", ctx.local_clone.display()))?;
        let mut fetch_opts = FetchOptions::new();
        fetch_opts.remote_callbacks(make_auth_callbacks());

        let mut builder = git2::build::RepoBuilder::new();
        builder.fetch_options(fetch_opts);
        builder.branch(&ctx.branch);
        while_private(&ctx.local_clone, || {
            let repo = builder
                .clone(&ctx.repo_url, &ctx.local_clone)
                .with_context(|| format!("failed to clone {}", ctx.safe_url()))?;
            protect_git_config(&repo)
        })?;
        return Ok(SyncStatus::Pulled);
    }

    if !ctx.auto_pull {
        return Ok(SyncStatus::Skipped);
    }

    pull(ctx)
}

/// What's currently sitting at the local-clone path. Used by
/// [`ensure_repo`] to decide between "clone fresh", "pull", "wipe + re-clone"
/// and "refuse to touch".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalCloneState {
    /// Path doesn't exist yet.
    Absent,
    /// Path is a directory that libgit2 can open as a repository.
    ValidRepo,
    /// Path is a directory but not a usable repo, and only contains
    /// `.git/` entries (or is empty) — looks like a half-clone we can
    /// safely wipe and retry.
    SafelyReplaceable,
    /// Path exists with unknown contents — needs manual intervention so
    /// hoppr doesn't trash someone's files.
    OccupiedNonRepo,
}

fn local_clone_state(path: &Path) -> LocalCloneState {
    if !path.exists() {
        return LocalCloneState::Absent;
    }
    if Repository::open(path).is_ok() {
        return LocalCloneState::ValidRepo;
    }
    if dir_holds_only_git_traces(path) {
        LocalCloneState::SafelyReplaceable
    } else {
        LocalCloneState::OccupiedNonRepo
    }
}

/// True when the directory is empty or only contains a (potentially
/// broken) `.git` entry — the recoverable residue of a failed clone.
fn dir_holds_only_git_traces(path: &Path) -> bool {
    let Ok(entries) = fs::read_dir(path) else {
        return false;
    };
    for entry in entries.flatten() {
        if entry.file_name() != ".git" {
            return false;
        }
    }
    true
}

/// True when libgit2 can open the configured clone as a repository.
/// Surfaced so callers don't have to import `git2` just to gate on
/// "is the local clone usable".
pub fn local_repo_ready(ctx: &SyncContext) -> bool {
    open_clone(ctx).is_ok()
}

/// Open the local clone, provided it belongs to the configured repo and
/// branch. A clone left over from other settings would otherwise be read
/// from, and pushed to, in place of the configured one.
fn open_clone(ctx: &SyncContext) -> Result<Repository> {
    let repo = Repository::open(&ctx.local_clone)
        .with_context(|| format!("failed to open repo: {}", ctx.local_clone.display()))?;
    let origin = repo
        .find_remote("origin")
        .context("missing origin remote")?
        .url()
        .unwrap_or_default()
        .to_string();
    if redact_url(&origin) != ctx.safe_url() {
        return Err(anyhow!(
            "{} is a clone of {}, not of {}. Remove it (unpushed edits are lost) or point \
             sync.local at a different path.",
            ctx.local_clone.display(),
            redact_url(&origin),
            ctx.safe_url()
        ));
    }
    if origin != ctx.repo_url {
        while_private(repo.path(), || {
            repo.remote_set_url("origin", &ctx.repo_url)
                .context("failed to update the credentials of origin")?;
            protect_git_config(&repo)
        })?;
    }
    protect_git_config(&repo)?;
    let head = repo
        .find_reference("HEAD")
        .context("HEAD missing")?
        .symbolic_target()
        .ok()
        .flatten()
        .map(str::to_string);
    if head.as_deref() != Some(format!("refs/heads/{}", ctx.branch).as_str()) {
        return Err(anyhow!(
            "{} is not on branch {}. Remove it (unpushed edits are lost) or point sync.local \
             at a different path.",
            ctx.local_clone.display(),
            ctx.branch
        ));
    }
    Ok(repo)
}

/// Make `.git/config` readable by the owner only: its remote URL can hold a
/// token. Needed after every write, as libgit2 replaces the file.
#[cfg(unix)]
fn protect_git_config(repo: &Repository) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = repo.path().join("config");
    fs::metadata(&path)
        .and_then(|meta| {
            if meta.permissions().mode() & 0o077 == 0 {
                return Ok(());
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        })
        .with_context(|| format!("failed to restrict access to {}", path.display()))
}

/// Run `write` with `dir` closed to other users. libgit2 creates the config
/// readable for everyone, so without this a token in it is exposed until
/// [`protect_git_config`] runs, which for a clone is the whole download.
#[cfg(unix)]
fn while_private(dir: &Path, write: impl FnOnce() -> Result<()>) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let set_mode = |permissions| {
        fs::set_permissions(dir, permissions)
            .with_context(|| format!("failed to restrict access to {}", dir.display()))
    };
    let before = fs::metadata(dir)
        .with_context(|| format!("failed to read {}", dir.display()))?
        .permissions();
    set_mode(fs::Permissions::from_mode(0o700))?;
    write()?;
    set_mode(before)
}

#[cfg(not(unix))]
fn while_private(_dir: &Path, write: impl FnOnce() -> Result<()>) -> Result<()> {
    write()
}

#[cfg(not(unix))]
fn protect_git_config(_repo: &Repository) -> Result<()> {
    Ok(())
}

/// Read the shared inventory from the clone; `None` when the repo does not
/// contain the tracked file yet.
pub fn load_inventory(ctx: &SyncContext) -> Result<Option<Inventory>> {
    let tracked = ctx.tracked_path();
    if !tracked.exists() {
        // Taking a deleted file for one the repo never had would let the
        // categories in the config file replace the shared ones.
        let repo = Repository::open(&ctx.local_clone)?;
        let head = repo.head().and_then(|head| head.peel_to_tree());
        if head.is_ok_and(|tree| tree.get_path(Path::new(&ctx.file_in_repo)).is_ok()) {
            return Err(anyhow!(
                "{} was deleted. Run `git checkout -- {}` in {} to restore it.",
                tracked.display(),
                ctx.file_in_repo,
                ctx.local_clone.display()
            ));
        }
        return Ok(None);
    }
    Inventory::load_from_path(&tracked).map(Some)
}

/// Cheap (local-only) probe of the synced clone. Returns `None` when sync
/// isn't configured or the clone isn't a usable git repo; otherwise the
/// bool reflects `git status` — true means there are uncommitted changes.
pub fn probe_dirty(sync: Option<&SyncConfig>) -> Option<bool> {
    let ctx = SyncContext::from(sync?)?;
    if !local_repo_ready(&ctx) {
        return None;
    }
    has_uncommitted_changes(&ctx).ok()
}

/// Move the clone to the remote tip, keeping edits of the tracked file that
/// were not pushed yet as uncommitted changes on top of it.
fn pull(ctx: &SyncContext) -> Result<SyncStatus> {
    let repo = open_clone(ctx)?;
    let recovery = recovery_path(ctx);
    if recovery.exists() {
        return Err(anyhow!(
            "an interrupted pull left your unpushed edits in {}. Copy what you need into {}, \
             then delete it.",
            recovery.display(),
            ctx.tracked_path().display()
        ));
    }
    {
        let mut remote = repo
            .find_remote("origin")
            .context("missing origin remote")?;

        let mut fetch_opts = FetchOptions::new();
        fetch_opts.remote_callbacks(make_auth_callbacks());

        remote
            .fetch(&[ctx.branch.as_str()], Some(&mut fetch_opts), None)
            .with_context(|| format!("failed to fetch {} {}", ctx.safe_url(), ctx.branch))?;
        remote.disconnect().ok();
    }

    let theirs = repo
        .find_reference("FETCH_HEAD")
        .context("FETCH_HEAD missing")?
        .peel_to_commit()?;
    let head = repo.head()?.peel_to_commit()?;
    let base_id = repo
        .merge_base(head.id(), theirs.id())
        .with_context(|| format!("no common history with {}", ctx.safe_url()))?;
    // Also when there is nothing to pull: a push publishes the whole branch.
    if !only_inventory_commits(&repo, base_id, head.id(), &ctx.file_in_repo)? {
        return Err(anyhow!(
            "branch {} has local commits that change more than {}, push or drop them with git \
             in {}",
            ctx.branch,
            ctx.file_in_repo,
            ctx.local_clone.display()
        ));
    }
    if base_id == theirs.id() {
        return Ok(SyncStatus::UpToDate);
    }
    let base = repo.find_commit(base_id)?;

    let merged = merge_unpushed_edits(&repo, ctx, &base, &theirs).with_context(|| {
        format!(
            "cannot combine unpushed edits in {} with the repo, resolve manually",
            ctx.tracked_path().display()
        )
    })?;
    move_to(&repo, ctx, &theirs, merged.as_ref())?;
    Ok(SyncStatus::PulledWithChanges)
}

/// Whether every commit after `base` up to `head` could be hoppr's own.
/// Checked one by one, since a change that was reverted later is still in
/// the history a push publishes.
fn only_inventory_commits(
    repo: &Repository,
    base: git2::Oid,
    head: git2::Oid,
    tracked: &str,
) -> Result<bool> {
    let mut walk = repo.revwalk()?;
    walk.push(head)?;
    walk.hide(base)?;
    for id in walk {
        let commit = repo.find_commit(id?)?;
        if commit.parent_count() != 1
            || !only_tracked_file_differs(
                repo,
                &commit.parent(0)?.tree()?,
                &commit.tree()?,
                tracked,
            )?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn only_tracked_file_differs(
    repo: &Repository,
    old: &Tree<'_>,
    new: &Tree<'_>,
    tracked: &str,
) -> Result<bool> {
    let diff = repo.diff_tree_to_tree(Some(old), Some(new), None)?;
    Ok(diff
        .deltas()
        .all(|delta| delta.new_file().path() == Some(Path::new(tracked))))
}

/// The tracked file as it should look on top of `theirs`, or `None` when
/// there is no local edit to carry over.
fn merge_unpushed_edits(
    repo: &Repository,
    ctx: &SyncContext,
    base: &Commit<'_>,
    theirs: &Commit<'_>,
) -> Result<Option<Inventory>> {
    let Some(ours) = load_inventory(ctx)? else {
        return Ok(None);
    };
    let committed = |commit: &Commit<'_>| -> Result<Inventory> {
        match commit.tree()?.get_path(Path::new(&ctx.file_in_repo)) {
            Ok(entry) => {
                let blob = entry.to_object(repo)?.peel_to_blob()?;
                Inventory::parse(std::str::from_utf8(blob.content())?)
            }
            Err(_) => Ok(Inventory::default()),
        }
    };
    let base = committed(base)?;
    if ours == base {
        return Ok(None);
    }
    Inventory::merge(&base, &ours, &committed(theirs)?).map(Some)
}

/// Where [`move_to`] keeps the tracked file while it works.
fn recovery_path(ctx: &SyncContext) -> PathBuf {
    let mut path = ctx.tracked_path();
    path.as_mut_os_string().push(".unpushed");
    path
}

/// Check out `target` and write `merged` over its tracked file. The previous
/// file is moved aside first and only removed once everything is in place,
/// so an unpushed edit is never without a copy on disk.
fn move_to(
    repo: &Repository,
    ctx: &SyncContext,
    target: &Commit<'_>,
    merged: Option<&Inventory>,
) -> Result<()> {
    let tracked = ctx.tracked_path();
    let aside = recovery_path(ctx);
    let had_file = tracked.exists();
    if had_file {
        fs::rename(&tracked, &aside)
            .with_context(|| format!("failed to move aside {}", tracked.display()))?;
    }

    // Safe mode: edits to other files in the clone make the pull fail
    // instead of being overwritten.
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.safe().recreate_missing(true);
    let moved = repo
        .checkout_tree(target.as_object(), Some(&mut checkout))
        .context("the clone has other local changes that the pull would overwrite");
    if let Err(err) = moved {
        if had_file {
            fs::rename(&aside, &tracked)
                .with_context(|| format!("failed to restore {}", tracked.display()))?;
        }
        return Err(err);
    }
    let refname = format!("refs/heads/{}", ctx.branch);
    repo.reference(&refname, target.id(), true, "hoppr pull")?;

    if let Some(merged) = merged {
        merged.save_to_path(&tracked)?;
    }
    if had_file {
        fs::remove_file(&aside).with_context(|| format!("failed to remove {}", aside.display()))?;
    }
    Ok(())
}

/// Publish the inventory in the clone. The clone is created or brought up to
/// date first, so edits others pushed meanwhile are kept. `local` seeds the
/// tracked file when the repo has none; an existing one is never replaced
/// by it.
pub fn push_inventory(ctx: &SyncContext, local: &Inventory, message: &str) -> Result<()> {
    let ctx = SyncContext {
        auto_pull: true,
        ..ctx.clone()
    };
    ensure_repo(&ctx)?;
    if load_inventory(&ctx)?.is_none() {
        local.save_to_path(ctx.tracked_path())?;
    }
    commit_and_push(&ctx, message)
}

/// Stage, commit and push the tracked config file.
///
/// Two libgit2 quirks worth knowing about:
///
/// * If the working-tree file already matches `HEAD`, we skip the commit
///   but **still attempt the push** — there may be unpushed local
///   commits left over from a previous round that silently failed.
/// * `remote.push` returns `Ok` even when the server rejects the ref
///   update. We install a `push_update_reference` callback to capture
///   per-ref status and turn rejections into hard errors so callers
///   (and the user's status bar) see the real result.
///
/// A failed push takes the new commit back, so the edit is an uncommitted
/// change again and the next pull can merge it.
fn commit_and_push(ctx: &SyncContext, message: &str) -> Result<()> {
    let repo = open_clone(ctx)?;

    let tracked = Path::new(&ctx.file_in_repo);
    let mut index = repo.index()?;
    index.add_path(tracked)?;
    let tree_oid = index.write_tree()?;
    let tree = repo.find_tree(tree_oid)?;

    let parent_commit = match repo.head() {
        Ok(head) => Some(head.peel_to_commit()?),
        Err(_) => None,
    };
    if let Some(parent) = &parent_commit
        && !only_tracked_file_differs(&repo, &parent.tree()?, &tree, &ctx.file_in_repo)?
    {
        return Err(anyhow!(
            "other files than {} are staged in {}, commit or unstage them with git first",
            ctx.file_in_repo,
            ctx.local_clone.display()
        ));
    }
    index.write()?;

    let needs_commit = match &parent_commit {
        Some(parent) => parent.tree()?.id() != tree.id(),
        None => true,
    };

    if needs_commit {
        let signature = make_signature(&repo)?;
        let parents: Vec<&Commit> = parent_commit.iter().collect();
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            message,
            &tree,
            &parents,
        )?;
    }

    let pushed = push_branch(&repo, ctx);
    if pushed.is_err()
        && needs_commit
        && let Some(parent) = &parent_commit
    {
        repo.reset(parent.as_object(), git2::ResetType::Mixed, None)
            .context("failed to take back the unpushed commit")?;
    }
    pushed
}

fn push_branch(repo: &Repository, ctx: &SyncContext) -> Result<()> {
    let mut remote = repo
        .find_remote("origin")
        .context("missing origin remote")?;

    let rejections: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut callbacks = make_auth_callbacks();
    {
        let rejections = rejections.clone();
        callbacks.push_update_reference(move |refname, status| {
            if let Some(msg) = status {
                rejections.borrow_mut().push(format!("{refname}: {msg}"));
            }
            Ok(())
        });
    }
    let mut push_opts = PushOptions::new();
    push_opts.remote_callbacks(callbacks);

    let refspec = format!("refs/heads/{0}:refs/heads/{0}", ctx.branch);
    remote
        .push(&[refspec.as_str()], Some(&mut push_opts))
        .with_context(|| format!("git push to {} failed", ctx.safe_url()))?;

    let rejections = rejections.borrow();
    if !rejections.is_empty() {
        return Err(anyhow!(
            "remote rejected the push: {}",
            rejections.join("; ")
        ));
    }
    Ok(())
}

fn make_signature(repo: &Repository) -> Result<Signature<'static>> {
    if let Ok(sig) = repo.signature() {
        let name = sig.name().unwrap_or("hoppr").to_string();
        let email = sig.email().unwrap_or("hoppr@localhost").to_string();
        return Ok(Signature::now(&name, &email)?);
    }
    Signature::now("hoppr", "hoppr@localhost").map_err(Into::into)
}

fn env_token() -> Option<(String, String)> {
    let user = std::env::var("HOPPR_GIT_USER").ok()?;
    let token = std::env::var("HOPPR_GIT_TOKEN").ok()?;
    Some((user, token))
}

/// Constructing an agent or key-file credential never fails for a missing
/// agent or an unusable key — libgit2 only finds out when it authenticates
/// with it, and reports that by asking for credentials again.
fn build_credential(
    attempt: &AuthAttempt,
    url: &str,
    username: Option<&str>,
) -> Result<Cred, git2::Error> {
    let ssh_user = username.unwrap_or("git");
    match attempt {
        AuthAttempt::Agent => Cred::ssh_key_from_agent(ssh_user),
        AuthAttempt::KeyFile(path) => Cred::ssh_key(ssh_user, None, path, None),
        AuthAttempt::EnvToken => {
            let (user, token) = env_token()
                .ok_or_else(|| git2::Error::from_str("HOPPR_GIT_USER/HOPPR_GIT_TOKEN unset"))?;
            Cred::userpass_plaintext(&user, &token)
        }
        AuthAttempt::CredentialHelper => {
            let config = git2::Config::open_default()?;
            Cred::credential_helper(&config, url, username)
        }
        AuthAttempt::Default => Cred::default(),
    }
}

fn default_key_files() -> Vec<PathBuf> {
    directories::UserDirs::new()
        .map(|dirs| private_key_files(&dirs.home_dir().join(".ssh")))
        .unwrap_or_default()
}

/// Private keys in `ssh_dir`: the standard filenames first (so a
/// less-likely candidate is not picked ahead of them), then any other
/// `id_*` file — covers custom-named keys like `id_work` — in name order.
fn private_key_files(ssh_dir: &Path) -> Vec<PathBuf> {
    const STANDARD: [&str; 4] = ["id_ed25519", "id_rsa", "id_ecdsa", "id_dsa"];
    let mut keys: Vec<PathBuf> = STANDARD
        .iter()
        .map(|name| ssh_dir.join(name))
        .filter(|path| path.is_file())
        .collect();
    let mut custom: Vec<PathBuf> = fs::read_dir(ssh_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_private_key_candidate(path) && !keys.contains(path))
        .collect();
    custom.sort();
    keys.extend(custom);
    keys
}

/// True for `~/.ssh` entries named `id_*` that are not the public half of
/// a key pair (`.pub`, in any letter case).
fn is_private_key_candidate(path: &Path) -> bool {
    let is_id_file = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("id_"));
    let is_public_key = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pub"));
    is_id_file && !is_public_key
}

/// Branch convenience helper used by `hoppr sync status`.
pub fn current_branch(ctx: &SyncContext) -> Result<String> {
    let repo = Repository::open(&ctx.local_clone)?;
    let head = repo.head()?;
    if head.is_branch() {
        let branch = git2::Branch::wrap(head);
        Ok(branch.name()?.unwrap_or("HEAD").to_string())
    } else {
        Ok("DETACHED".into())
    }
}

pub fn has_uncommitted_changes(ctx: &SyncContext) -> Result<bool> {
    let repo = Repository::open(&ctx.local_clone)?;
    let statuses = repo.statuses(None)?;
    Ok(statuses
        .iter()
        .any(|s| !s.status().is_ignored() && s.status() != git2::Status::CURRENT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_https_credentials() {
        assert_eq!(
            redact_url("https://alice:secret@github.com/x/y.git"),
            "https://github.com/x/y.git"
        );
        assert_eq!(
            redact_url("https://token@github.com/x/y.git"),
            "https://github.com/x/y.git"
        );
    }

    #[test]
    fn leaves_plain_urls_alone() {
        assert_eq!(
            redact_url("https://github.com/x/y.git"),
            "https://github.com/x/y.git"
        );
        assert_eq!(
            redact_url("git@github.com:x/y.git"),
            "git@github.com:x/y.git"
        );
        assert_eq!(
            redact_url("ssh://git@github.com/x"),
            "ssh://git@github.com/x"
        );
    }

    #[test]
    fn redacts_passwords_but_keeps_the_user_for_other_schemes() {
        assert_eq!(
            redact_url("ssh://git:secret@host.example/team/repo.git"),
            "ssh://git@host.example/team/repo.git"
        );
        assert_eq!(
            redact_url("ssh://git:secret@host.example:2222/repo@v2.git"),
            "ssh://git@host.example:2222/repo@v2.git"
        );
        assert_eq!(
            redact_url("git+ssh://deploy:p@ss:word@host.example/x"),
            "git+ssh://deploy@host.example/x"
        );
        assert_eq!(
            redact_url("git://bob:secret@host.example/x"),
            "git://bob@host.example/x"
        );
        assert_eq!(
            redact_url("ftp://:secret@host.example/x"),
            "ftp://host.example/x"
        );
        assert_eq!(
            redact_url("HTTPS://alice:secret@host.example/x"),
            "HTTPS://host.example/x"
        );
    }

    #[test]
    fn leaves_urls_without_a_password_alone() {
        assert_eq!(
            redact_url("ssh://git@host.example:2222/x"),
            "ssh://git@host.example:2222/x"
        );
        assert_eq!(
            redact_url("ssh://host.example/path:with@signs"),
            "ssh://host.example/path:with@signs"
        );
        assert_eq!(
            redact_url("git@host.example:team/repo@v2.git"),
            "git@host.example:team/repo@v2.git"
        );
        assert_eq!(redact_url("/srv/git/a://b:c@d"), "/srv/git/a://b:c@d");
    }

    #[test]
    fn redaction_ignores_at_signs_outside_the_authority() {
        assert_eq!(
            redact_url("https://host.example/path@x"),
            "https://host.example/path@x"
        );
        assert_eq!(
            redact_url("https://host.example/repo?ref=a@b"),
            "https://host.example/repo?ref=a@b"
        );
        assert_eq!(
            redact_url("https://host.example?ref=a@b"),
            "https://host.example?ref=a@b"
        );
        assert_eq!(
            redact_url("http://host.example#frag@x"),
            "http://host.example#frag@x"
        );
        assert_eq!(
            redact_url("https://alice:secret@host.example/team@org/repo.git"),
            "https://host.example/team@org/repo.git"
        );
    }

    #[test]
    fn private_key_candidates_are_id_files_without_pub_extension() {
        assert!(is_private_key_candidate(Path::new("/h/.ssh/id_ed25519")));
        assert!(is_private_key_candidate(Path::new("/h/.ssh/id_work")));
        assert!(is_private_key_candidate(Path::new("/h/.ssh/id_work.pem")));
        assert!(!is_private_key_candidate(Path::new("/h/.ssh/id_work.pub")));
        assert!(!is_private_key_candidate(Path::new("/h/.ssh/id_work.PUB")));
        assert!(!is_private_key_candidate(Path::new("/h/.ssh/known_hosts")));
        assert!(!is_private_key_candidate(Path::new("/h/.ssh/config")));
    }

    fn drain(
        sequence: &mut AuthSequence,
        allowed: git2::CredentialType,
        keys: &[PathBuf],
        env_token_set: bool,
    ) -> Vec<AuthAttempt> {
        std::iter::from_fn(|| sequence.next(allowed, keys, env_token_set)).collect()
    }

    #[test]
    fn ssh_sequence_tries_the_agent_then_every_key_then_stops() {
        let keys = [
            PathBuf::from("/h/.ssh/id_ed25519"),
            "/h/.ssh/id_work".into(),
        ];
        let mut sequence = AuthSequence::default();
        assert_eq!(
            drain(&mut sequence, git2::CredentialType::SSH_KEY, &keys, true),
            vec![
                AuthAttempt::Agent,
                AuthAttempt::KeyFile(keys[0].clone()),
                AuthAttempt::KeyFile(keys[1].clone()),
            ]
        );
        assert_eq!(
            sequence.next(git2::CredentialType::SSH_KEY, &keys, true),
            None
        );
    }

    #[test]
    fn https_sequence_tries_the_env_token_before_the_helper() {
        let allowed = git2::CredentialType::USER_PASS_PLAINTEXT;
        assert_eq!(
            drain(&mut AuthSequence::default(), allowed, &[], true),
            vec![AuthAttempt::EnvToken, AuthAttempt::CredentialHelper]
        );
        assert_eq!(
            drain(&mut AuthSequence::default(), allowed, &[], false),
            vec![AuthAttempt::CredentialHelper]
        );
    }

    #[test]
    fn auth_plan_keeps_the_documented_order_across_types() {
        let keys = [PathBuf::from("/h/.ssh/id_rsa")];
        let allowed = git2::CredentialType::SSH_KEY
            | git2::CredentialType::USER_PASS_PLAINTEXT
            | git2::CredentialType::DEFAULT;
        assert_eq!(
            auth_plan(allowed, &keys, true),
            vec![
                AuthAttempt::Agent,
                AuthAttempt::KeyFile(keys[0].clone()),
                AuthAttempt::EnvToken,
                AuthAttempt::CredentialHelper,
                AuthAttempt::Default,
            ]
        );
    }

    #[test]
    fn auth_sequence_offers_nothing_for_unsupported_types() {
        let mut sequence = AuthSequence::default();
        let keys = [PathBuf::from("/h/.ssh/id_rsa")];
        assert_eq!(
            sequence.next(git2::CredentialType::SSH_CUSTOM, &keys, true),
            None
        );
        assert!(sequence.offered.is_empty());
    }

    #[test]
    fn auth_sequence_does_not_repeat_when_allowed_types_change() {
        let keys = [PathBuf::from("/h/.ssh/id_rsa")];
        let mut sequence = AuthSequence::default();
        let ssh = git2::CredentialType::SSH_KEY;
        let both = ssh | git2::CredentialType::USER_PASS_PLAINTEXT;
        assert_eq!(sequence.next(ssh, &keys, false), Some(AuthAttempt::Agent));
        assert_eq!(
            drain(&mut sequence, both, &keys, false),
            vec![
                AuthAttempt::KeyFile(keys[0].clone()),
                AuthAttempt::CredentialHelper
            ]
        );
    }

    #[test]
    fn private_key_files_lists_standard_names_first_without_duplicates() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        for name in [
            "id_work",
            "id_rsa",
            "id_ed25519",
            "id_ed25519.pub",
            "id_alpha",
            "known_hosts",
        ] {
            fs::write(tmp.path().join(name), "x").expect("write");
        }
        fs::create_dir(tmp.path().join("id_dir")).expect("mkdir");
        let names: Vec<String> = private_key_files(tmp.path())
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["id_ed25519", "id_rsa", "id_alpha", "id_work"]);
    }

    #[test]
    fn private_key_files_is_empty_without_an_ssh_dir() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        assert!(private_key_files(&tmp.path().join("missing")).is_empty());
    }

    #[test]
    fn expand_path_resolves_only_the_own_home() {
        let home = directories::UserDirs::new().expect("home");
        assert_eq!(expand_path("~"), home.home_dir());
        assert_eq!(expand_path("~/a/b"), home.home_dir().join("a/b"));
        assert_eq!(expand_path("~bob/a"), PathBuf::from("~bob/a"));
        assert_eq!(expand_path("/srv/~/a"), PathBuf::from("/srv/~/a"));
    }

    /// A bare repo holding `config.yaml` with hosts a and b, plus one clone
    /// per simulated user.
    struct Team {
        dir: tempfile::TempDir,
    }

    fn hosts(names: &[&str]) -> Inventory {
        Inventory {
            categories: vec![crate::config::Category {
                name: "team".into(),
                icon: None,
                hosts: names
                    .iter()
                    .map(|name| crate::config::Host {
                        name: (*name).into(),
                        ip: "10.0.0.1".into(),
                        ..Default::default()
                    })
                    .collect(),
            }],
        }
    }

    impl Team {
        fn new() -> Self {
            let team = Self {
                dir: tempfile::TempDir::new().expect("tempdir"),
            };
            team.add_repo("remote.git");
            team
        }

        fn add_repo(&self, name: &str) {
            let repo = Repository::init_bare(self.dir.path().join(name)).expect("init");
            let yaml = yaml_serde::to_string(&hosts(&["a", "b"])).expect("yaml");
            let mut tree = repo.treebuilder(None).expect("treebuilder");
            let blob = repo.blob(yaml.as_bytes()).expect("blob");
            tree.insert("config.yaml", blob, 0o100_644).expect("insert");
            let readme = repo.blob(b"hello").expect("blob");
            tree.insert("README.md", readme, 0o100_644).expect("insert");
            let tree = repo.find_tree(tree.write().expect("tree")).expect("tree");
            let sig = Signature::now("t", "t@example.com").expect("signature");
            repo.commit(Some("refs/heads/main"), &sig, &sig, "init", &tree, &[])
                .expect("commit");
        }

        fn user(&self, name: &str) -> SyncContext {
            SyncContext {
                repo_url: self.dir.path().join("remote.git").to_string_lossy().into(),
                branch: "main".into(),
                file_in_repo: "config.yaml".into(),
                local_clone: self.dir.path().join(name),
                auto_pull: true,
            }
        }

        fn published(&self, repo: &str) -> Inventory {
            let repo = Repository::open(self.dir.path().join(repo)).expect("open");
            let object = repo.revparse_single("main:config.yaml").expect("file");
            let blob = object.peel_to_blob().expect("blob");
            Inventory::parse(std::str::from_utf8(blob.content()).expect("utf8")).expect("yaml")
        }
    }

    fn edit(ctx: &SyncContext, names: &[&str]) {
        hosts(names)
            .save_to_path(ctx.tracked_path())
            .expect("save edit");
    }

    fn read(ctx: &SyncContext) -> Inventory {
        load_inventory(ctx).expect("readable").expect("present")
    }

    #[test]
    fn a_first_push_keeps_the_published_inventory() {
        let team = Team::new();
        let ctx = team.user("new");
        push_inventory(&ctx, &Inventory::default(), "push").expect("push");
        assert_eq!(team.published("remote.git"), hosts(&["a", "b"]));
        assert_eq!(read(&ctx), hosts(&["a", "b"]));
    }

    #[test]
    fn a_push_seeds_a_repo_without_the_tracked_file() {
        let team = Team::new();
        let mut ctx = team.user("new");
        ctx.file_in_repo = "lab.yaml".into();
        push_inventory(&ctx, &hosts(&["mine"]), "push").expect("push");

        let mut other = team.user("other");
        other.file_in_repo = "lab.yaml".into();
        ensure_repo(&other).expect("clone");
        assert_eq!(read(&other), hosts(&["mine"]));
    }

    #[test]
    fn a_path_with_a_current_dir_segment_still_follows_the_team() {
        let team = Team::new();
        let (ann, bob) = (team.user("ann"), team.user("bob"));
        let bob = SyncContext::from(&SyncConfig {
            repo: Some(bob.repo_url.clone()),
            path: Some(format!("./{}", bob.file_in_repo)),
            local: Some(bob.local_clone.to_string_lossy().into_owned()),
            ..SyncConfig::default()
        })
        .expect("context");
        ensure_repo(&ann).expect("clone");
        ensure_repo(&bob).expect("clone");
        edit(&ann, &["a", "b", "ann"]);
        push_inventory(&ann, &Inventory::default(), "push").expect("push");
        ensure_repo(&bob).expect("pull");
        assert_eq!(read(&bob), hosts(&["a", "b", "ann"]));
    }

    #[test]
    fn an_absolute_path_cannot_leave_the_clone() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let outside = dir.path().join("outside.yaml");
        let ctx = SyncContext::from(&SyncConfig {
            repo: Some("https://host.example/x.git".into()),
            path: Some(outside.to_string_lossy().into_owned()),
            ..SyncConfig::default()
        })
        .expect("context");
        assert_eq!(ctx.file_in_repo, "config.yaml");
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_is_closed_to_others_only_while_writing() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().expect("tempdir");
        let mode = || {
            let meta = fs::metadata(dir.path()).expect("stat");
            meta.permissions().mode() & 0o777
        };
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).expect("chmod");
        while_private(dir.path(), || {
            assert_eq!(mode(), 0o700);
            Ok(())
        })
        .expect("runs");
        assert_eq!(mode(), 0o755);
    }

    #[cfg(unix)]
    #[test]
    fn the_git_config_of_the_clone_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let team = Team::new();
        let ann = team.user("ann");
        let config = ann.local_clone.join(".git/config");
        let mode = || fs::metadata(&config).expect("stat").permissions().mode() & 0o777;
        ensure_repo(&ann).expect("clone");
        assert_eq!(mode(), 0o600);
        fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(local_repo_ready(&ann));
        assert_eq!(mode(), 0o600);
    }

    #[test]
    fn concurrent_edits_are_merged_on_push() {
        let team = Team::new();
        let (ann, bob) = (team.user("ann"), team.user("bob"));
        ensure_repo(&ann).expect("clone");
        ensure_repo(&bob).expect("clone");
        edit(&ann, &["a", "b", "ann"]);
        edit(&bob, &["b", "bob"]);
        assert_eq!(probe(&bob), Some(true));

        push_inventory(&ann, &Inventory::default(), "push").expect("push");
        push_inventory(&bob, &Inventory::default(), "push").expect("push");
        assert_eq!(team.published("remote.git"), hosts(&["b", "ann", "bob"]));
        assert_eq!(probe(&bob), Some(false));
        assert_eq!(
            ensure_repo(&ann).expect("pull"),
            SyncStatus::PulledWithChanges
        );
        assert_eq!(read(&ann), hosts(&["b", "ann", "bob"]));
    }

    fn probe(ctx: &SyncContext) -> Option<bool> {
        has_uncommitted_changes(ctx).ok()
    }

    #[test]
    fn a_pull_keeps_an_unpushed_edit() {
        let team = Team::new();
        let (ann, bob) = (team.user("ann"), team.user("bob"));
        ensure_repo(&ann).expect("clone");
        ensure_repo(&bob).expect("clone");
        edit(&ann, &["a", "b", "ann"]);
        push_inventory(&ann, &Inventory::default(), "push").expect("push");

        edit(&bob, &["a", "b", "bob"]);
        ensure_repo(&bob).expect("pull");
        assert_eq!(read(&bob), hosts(&["a", "b", "ann", "bob"]));
        assert_eq!(probe(&bob), Some(true));
        assert_eq!(ensure_repo(&bob).expect("pull"), SyncStatus::UpToDate);
    }

    #[test]
    fn a_conflicting_pull_changes_nothing() {
        let team = Team::new();
        let (ann, bob) = (team.user("ann"), team.user("bob"));
        ensure_repo(&ann).expect("clone");
        ensure_repo(&bob).expect("clone");
        edit(&ann, &["b"]);
        push_inventory(&ann, &Inventory::default(), "push").expect("push");

        let mut changed = hosts(&["a", "b"]);
        changed.categories[0].hosts[0].ip = "10.9.9.9".into();
        changed.save_to_path(bob.tracked_path()).expect("save");
        let err = push_inventory(&bob, &Inventory::default(), "push").expect_err("conflict");
        assert!(format!("{err:#}").contains("\"a\" was changed"), "{err:#}");
        assert_eq!(read(&bob), changed);
        assert_eq!(team.published("remote.git"), hosts(&["b"]));
    }

    #[test]
    fn a_pull_does_not_overwrite_other_edited_files() {
        let team = Team::new();
        let (ann, bob) = (team.user("ann"), team.user("bob"));
        ensure_repo(&ann).expect("clone");
        ensure_repo(&bob).expect("clone");
        let mut readme = ann.clone();
        readme.file_in_repo = "README.md".into();
        fs::write(readme.tracked_path(), "categories: []").expect("write");
        commit_and_push(&readme, "docs").expect("push");

        fs::write(bob.local_clone.join("README.md"), "my notes").expect("write");
        edit(&bob, &["a"]);
        ensure_repo(&bob).expect_err("README differs");
        assert_eq!(read(&bob), hosts(&["a"]));
        let notes = fs::read_to_string(bob.local_clone.join("README.md")).expect("read");
        assert_eq!(notes, "my notes");
    }

    #[test]
    fn a_failed_push_leaves_the_edit_uncommitted() {
        let team = Team::new();
        let ctx = team.user("ann");
        ensure_repo(&ctx).expect("clone");
        edit(&ctx, &["a"]);
        let (remote, gone) = (
            team.dir.path().join("remote.git"),
            team.dir.path().join("gone"),
        );
        fs::rename(&remote, &gone).expect("rename");
        commit_and_push(&ctx, "push").expect_err("remote is gone");
        assert_eq!(probe(&ctx), Some(true));

        fs::rename(&gone, &remote).expect("rename");
        push_inventory(&ctx, &Inventory::default(), "push").expect("push");
        assert_eq!(team.published("remote.git"), hosts(&["a"]));
    }

    #[test]
    fn a_leftover_local_commit_is_merged_with_a_moved_remote() {
        let team = Team::new();
        let (ann, bob) = (team.user("ann"), team.user("bob"));
        ensure_repo(&ann).expect("clone");
        ensure_repo(&bob).expect("clone");
        edit(&bob, &["a", "b", "bob"]);
        let repo = open_clone(&bob).expect("open");
        let mut index = repo.index().expect("index");
        index.add_path(Path::new("config.yaml")).expect("add");
        index.write().expect("write");
        let tree = repo
            .find_tree(index.write_tree().expect("tree"))
            .expect("tree");
        let sig = Signature::now("t", "t@example.com").expect("signature");
        let parent = repo.head().expect("head").peel_to_commit().expect("commit");
        repo.commit(Some("HEAD"), &sig, &sig, "old", &tree, &[&parent])
            .expect("commit");

        edit(&ann, &["a", "b", "ann"]);
        push_inventory(&ann, &Inventory::default(), "push").expect("push");
        push_inventory(&bob, &Inventory::default(), "push").expect("push");
        assert_eq!(
            team.published("remote.git"),
            hosts(&["a", "b", "ann", "bob"])
        );
    }

    fn commit_file(ctx: &SyncContext, file: &str, content: &str) {
        fs::write(ctx.local_clone.join(file), content).expect("write");
        let repo = Repository::open(&ctx.local_clone).expect("open");
        let mut index = repo.index().expect("index");
        index.add_path(Path::new(file)).expect("add");
        index.write().expect("write");
        let tree = repo
            .find_tree(index.write_tree().expect("tree"))
            .expect("tree");
        let sig = Signature::now("t", "t@example.com").expect("signature");
        let parent = repo.head().expect("head").peel_to_commit().expect("commit");
        repo.commit(Some("HEAD"), &sig, &sig, "manual", &tree, &[&parent])
            .expect("commit");
    }

    fn published_commits(team: &Team) -> usize {
        let repo = Repository::open(team.dir.path().join("remote.git")).expect("open");
        let mut walk = repo.revwalk().expect("walk");
        walk.push_ref("refs/heads/main").expect("main");
        walk.count()
    }

    #[test]
    fn a_push_does_not_publish_commits_to_other_files() {
        let team = Team::new();
        let ctx = team.user("ann");
        ensure_repo(&ctx).expect("clone");
        commit_file(&ctx, "README.md", "secret");
        push_inventory(&ctx, &Inventory::default(), "push").expect_err("README commit");

        // Taken back, the secret is gone from the files but not the history.
        commit_file(&ctx, "README.md", "hello");
        push_inventory(&ctx, &Inventory::default(), "push").expect_err("README commits");
        assert_eq!(published_commits(&team), 1);
    }

    #[test]
    fn a_push_does_not_publish_other_staged_files() {
        let team = Team::new();
        let ctx = team.user("ann");
        ensure_repo(&ctx).expect("clone");
        edit(&ctx, &["a"]);
        fs::write(ctx.local_clone.join("notes.txt"), "secret").expect("write");
        let repo = Repository::open(&ctx.local_clone).expect("open");
        let mut index = repo.index().expect("index");
        index.add_path(Path::new("notes.txt")).expect("add");
        index.write().expect("write");

        push_inventory(&ctx, &Inventory::default(), "push").expect_err("staged file");
        assert_eq!(published_commits(&team), 1);
        assert_eq!(read(&ctx), hosts(&["a"]));
    }

    #[test]
    fn a_deleted_inventory_is_not_replaced_by_the_local_one() {
        let team = Team::new();
        let ctx = team.user("ann");
        ensure_repo(&ctx).expect("clone");
        fs::remove_file(ctx.tracked_path()).expect("remove");
        load_inventory(&ctx).expect_err("missing, not absent from the repo");
        push_inventory(&ctx, &hosts(&["mine"]), "push").expect_err("missing");
        assert_eq!(team.published("remote.git"), hosts(&["a", "b"]));
    }

    #[test]
    fn a_pull_does_not_overwrite_a_recovery_file() {
        let team = Team::new();
        let (ann, bob) = (team.user("ann"), team.user("bob"));
        ensure_repo(&ann).expect("clone");
        ensure_repo(&bob).expect("clone");
        edit(&ann, &["a", "b", "ann"]);
        push_inventory(&ann, &Inventory::default(), "push").expect("push");

        let recovery = bob.local_clone.join("config.yaml.unpushed");
        fs::write(&recovery, "precious").expect("write");
        let err = ensure_repo(&bob).expect_err("recovery file");
        assert!(
            format!("{err:#}").contains("config.yaml.unpushed"),
            "{err:#}"
        );
        assert_eq!(fs::read_to_string(&recovery).expect("read"), "precious");
        assert_eq!(read(&bob), hosts(&["a", "b"]));

        fs::remove_file(&recovery).expect("remove");
        ensure_repo(&bob).expect("pull");
        assert!(!recovery.exists());
    }

    #[test]
    fn a_clone_of_another_repo_or_branch_is_refused() {
        let team = Team::new();
        team.add_repo("other.git");
        let ctx = team.user("ann");
        ensure_repo(&ctx).expect("clone");
        edit(&ctx, &["secret"]);

        let mut moved = ctx.clone();
        moved.repo_url = team.dir.path().join("other.git").to_string_lossy().into();
        assert!(!local_repo_ready(&moved));
        push_inventory(&moved, &Inventory::default(), "push").expect_err("wrong repo");
        assert_eq!(team.published("remote.git"), hosts(&["a", "b"]));
        assert_eq!(team.published("other.git"), hosts(&["a", "b"]));

        let mut branch = ctx.clone();
        branch.branch = "dev".into();
        assert!(!local_repo_ready(&branch));
    }

    #[test]
    fn rejects_parent_traversal_in_repo_path() {
        let sync = SyncConfig {
            repo: Some("git@github.com:x/y.git".into()),
            path: Some("../../etc/passwd".into()),
            ..Default::default()
        };
        let ctx = SyncContext::from(&sync).unwrap();
        // Falls back to the safe default instead of honoring `..`.
        assert_eq!(ctx.file_in_repo, "config.yaml");
    }

    #[test]
    fn local_clone_state_classifies_absent_dir() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let missing = tmp.path().join("does-not-exist");
        assert_eq!(local_clone_state(&missing), LocalCloneState::Absent);
    }

    #[test]
    fn local_clone_state_classifies_empty_dir_as_replaceable() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        assert_eq!(
            local_clone_state(tmp.path()),
            LocalCloneState::SafelyReplaceable
        );
    }

    #[test]
    fn local_clone_state_classifies_dir_with_only_broken_git_as_replaceable() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        // A failed clone often leaves an empty .git/ behind that
        // Repository::open can't load.
        fs::create_dir(tmp.path().join(".git")).expect("create .git");
        assert_eq!(
            local_clone_state(tmp.path()),
            LocalCloneState::SafelyReplaceable
        );
    }

    #[test]
    fn local_clone_state_refuses_to_clobber_unknown_contents() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        fs::write(tmp.path().join("notes.txt"), "important user data").expect("write");
        assert_eq!(
            local_clone_state(tmp.path()),
            LocalCloneState::OccupiedNonRepo
        );
    }

    #[test]
    fn local_clone_state_recognises_real_git_repo() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        Repository::init(tmp.path()).expect("init repo");
        assert_eq!(local_clone_state(tmp.path()), LocalCloneState::ValidRepo);
    }
}
