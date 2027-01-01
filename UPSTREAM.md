# Upstream merge policy

This repository is a fork of [`zed-industries/gpui`](https://github.com/zed-industries/gpui),
the standalone GPUI repository. It brings in the crates and the build
configuration, not the repository scaffolding (CI workflows, website, docs
book, agent skills, release notes).

Until 2026-12-13 it followed the `zed-industries/zed` monorepo, which moved
GPUI out in Zed #68052. The new repository has rewritten history with no common
ancestor, so `3f62d3a9bf` joins the two with an `ours` merge of
`zed-industries/gpui` `2383c13188`, whose crates match Zed `5e63e6da9f`, the
last Zed commit this fork merged. Later merges follow `zed-industries/gpui`
directly. `git blame` reaches both histories.

It also carries a second upstream: `crates/gpui_base` is the `gpui-base` crate
of `longbridge/gpui-component`, followed through a vendor branch. See
[gpui-base](#gpui-base).

## Branch structure

`main` is the trunk of this fork. There is no mirror branch for upstream. To
refer to the upstream state, use the `upstream/main` remote-tracking ref after
`git fetch upstream` (`https://github.com/zed-industries/gpui.git`).

`vendor/gpui-component` is gpui-component's own history, reduced to
`crates/base` and never edited by hand. `main` merges it. See
[gpui-base](#gpui-base).

## What to bring in

- `main` is merged with `upstream/main` **daily** by a scheduled cloud agent
  (see [Automated daily sync](#automated-daily-sync)) so drift never piles up.
  Manual merges follow the same procedure.
- If you only need a single small fix, prefer `git cherry-pick -x <sha>` over a
  merge (`-x` records the source sha in the commit message).
- Only changes to `crates/`, `assets/` and the root build configuration
  (`Cargo.toml`, `rust-toolchain.toml`, `rustfmt.toml`, `clippy.toml`,
  `.cargo`, `.config`) are relevant. Everything else resolves as a deletion.

## Merge procedure

Run `script/sync-upstream` on a clean checkout of a work branch. It adds or
repoints the `upstream` remote, stops if nothing relevant changed (see
[Automated daily sync](#automated-daily-sync), step 1), merges `upstream/main`,
does the mechanical part of the categories below, and commits with the default
message if nothing is left. It also prints the files this fork modified that
upstream changed too.

It exits 0 when the merge is committed or there was nothing relevant, 2 when
something is left with the merge in progress, and 1 on any other error. On 2,
resolve what it lists, run `cargo metadata --format-version 1 >/dev/null` so
`Cargo.lock` matches the manifests, `git add` everything, and
`git commit --no-edit`.

Conflicts fall into three categories:

1. **Repository scaffolding**
   Upstream modified a file this fork deleted (`DU`): the script deletes it
   again. Files upstream *added* outside `crates/` and `assets/` are removed.
   The root `README.md` is the fork's and keeps our side.
   A new upstream crate under `crates/` is kept but not added to the
   workspace; the script reports it and exits 2. Decide on it with
   [When upstream adds a new crate](#when-upstream-adds-a-new-crate).

2. **Root `Cargo.toml` / `Cargo.lock`**
   The root manifest is upstream's, plus:
   - the members `crates/gpui_base` and `crates/gpui_shader`,
   - `gpui_shader`, `naga` and `wintab` for the fork's own changes,
   - the keys [gpui-base](#gpui-base) owns.
   Accept everything else upstream changes. The script takes our `Cargo.lock`
   and regenerates it with `cargo metadata` before committing, so the
   committed lock matches the manifests.

3. **Fork changes**
   Upstream changed code the fork also changed. Take upstream's structure and
   reapply the fork change on top of it; `studio-docs/gpui/` describes each
   one. Upstream's own tests and benches can also stop compiling against the
   fork's types: a `ContentMask` literal needs `..Default::default()`, a
   `pad` field the fork replaced with `corner_smoothing` takes `0.`, and a
   match on `AtlasTextureKind` needs `PolychromeWide`.

## When upstream adds a new crate

1. Check the crate's `license` field and `LICENSE-*` files. **Only Apache-2.0 is
   allowed.**
2. Add it to `members` if it is in upstream's `members`. Its
   `workspace.dependencies` entry arrives with upstream's manifest.

## Post-merge verification (mandatory)

Run `script/verify`. It prints one line per check and exits 1 if any check
failed or was skipped:

- `cargo check --workspace`, `cargo test -p gpui_sum_tree -p gpui`, and
  `script/check-licenses` (full license audit, see below),
- `gpui_platform_macos`, `gpui_platform_ios` (with `runtime_shaders`) and
  `gpui-base` for `aarch64-apple-darwin` and `aarch64-apple-ios`, with
  `DOCS_RS=1` so `gpui_platform_apple`'s build script writes placeholder
  shaders instead of running the Metal compiler,
- `gpui_platform_windows` for `x86_64-pc-windows-msvc`. A failure caused by a
  missing Windows build tool (for example `llvm-rc` for gpui's resource file)
  is reported as *unverified*, not failed.

Logs go to `$VERIFY_LOG_DIR` or a new temporary directory.

`script/check-licenses` verifies that every local crate is Apache-2.0 and that
the dependency graph contains no unavoidable copyleft (GPL/AGPL and similar with
no permissive OR-alternative); it fails on any violation. Also confirm that the
modification notice in the README (§4(b)) still covers the new changes.

## What not to do

- Do not put app-specific hacks into this repository that upstream does not
  have. Patches must be general-purpose features.
- Do not keep application crates here (an HTTP client, an async runtime
  bridge). Applications that use GPUI provide those.

## gpui-base

`crates/gpui_base` is `crates/base` of
[`longbridge/gpui-component`](https://github.com/longbridge/gpui-component).
Upstream builds it against the GPUI crates published on crates.io from
`zed-industries/gpui`; here it builds against the crates of this repository.
Nothing else from gpui-component is brought in.

Upstream's commits are kept as they are, with their original hashes:

```
kit-upstream/main ──merge──▶ vendor/gpui-component ──merge──▶ main
(gpui-component)             (only crates/base)               (crates/gpui_base)
```

- `vendor/gpui-component` starts from an upstream commit with one commit that
  removes everything but `crates/base`. Each update merges `kit-upstream/main`
  into it and removes again whatever upstream changed or added outside
  `crates/base`. Nothing else is ever committed to it, so it never conflicts
  inside `crates/base`.
- `main` merged it once and moved `crates/base` to `crates/gpui_base` in that
  merge. Later merges carry upstream's edits to existing files through git's
  rename detection. Files upstream *adds* arrive under `crates/base`, or under
  `crates/gpui_base` as a `UA` file location conflict when git's directory
  rename detection places them; `script/sync-gpui-base` handles both. The fork
  changes below are ordinary commits on `main`.
- `git blame` on `crates/gpui_base` reaches upstream's commits. A path-limited
  `git log -- crates/gpui_base/...` stops at the first merge, as with any move;
  use `git log --follow` for one file.

### Fork changes in `crates/gpui_base`

Show them with `git diff vendor/gpui-component:crates/base HEAD:crates/gpui_base`.
A merge must keep all of them:

1. **Rounded content masks.** Every `gpui::ContentMask` struct literal needs
   `..Default::default()` for `corner_radii`.
2. **GPUI API drift.** This repository follows `zed-industries/gpui` `main`
   daily, so it can be ahead of the release upstream compiles against. Minimal
   source adaptations for those differences live here. Prefer the shape
   upstream GPUI's own callers use for the new API.
3. **Closed dock extent hook.** `DockAreaRenderer::closed_dock_extent` in
   `src/dock/dock_area.rs` lets a renderer decide how much room a closed dock
   keeps. Its default returns `CLOSED_BOTTOM_STRIP` for the bottom dock and zero
   otherwise, so upstream's behavior is unchanged. Base reads it in
   `render_dock` for a closed dock, and in `resize_dock` and `end_dock_resize`
   where upstream uses `CLOSED_BOTTOM_STRIP`. A dock may be dragged below its
   minimum and shut only when its closed extent is above zero (upstream: only
   the bottom dock), since a dock that keeps nothing also loses the handle that
   would drag it open again. If upstream adds another use of
   `CLOSED_BOTTOM_STRIP` in the resize or render path, route it through the hook
   too.

4. **No Fast engine.** `crates/gpui_base/Cargo.toml` has no `gpui-fast` or
   `gpui-fast-platform` dependency, optional or dev, and the `gpui-fast`
   feature is empty. `gpui-fast` declares `links = "gpui"`, as this
   repository's `gpui` does, and Cargo rejects two such packages in one graph
   even when the optional one is not enabled. This is the only edit to that manifest; keep
   it when upstream changes the file, and do not add `gpui-fast*` keys to the
   root `Cargo.toml`.

5. **Touch-sized resize handles on iOS.** `HANDLE_PADDING` in
   `src/resizable/resize_handle.rs` is `px(9.5)` under `target_os = "ios"`, so a
   handle's band is 20 px for a finger while its 1 px line stays the same.
   Other targets keep upstream's `px(4.)`.

Apart from fork change 4, `crates/gpui_base/Cargo.toml` is not edited. It names
its dependencies with `workspace = true`, and the root `Cargo.toml` provides
those keys:

- `gpui`, `gpui_macros`, `gpui_platform`: the crates of this repository,
  already in `[workspace.dependencies]`.
- `sum-tree`: points at this repository's `crates/sum_tree` (package
  `gpui_sum_tree`, the package upstream names).
- `lsp-types`, `ropey`, `smol`, `tracing`:
  copied from gpui-component's root `Cargo.toml`
  (`git show kit-upstream/main:Cargo.toml`). When an upstream GPUI merge
  changes one of these keys, keep ours.
- Every other key it uses is shared with the GPUI entries.

When upstream starts using a workspace key the root does not have, add it with
upstream's value. If the key names a GPUI package that this repository has a
crate for, point it at that crate instead.

### Merging gpui-base

Run `script/sync-gpui-base` on a clean checkout of the branch to merge into. It
adds the `kit-upstream` remote if missing, and then:

1. updates `vendor/gpui-component` from `origin` if `origin` is ahead,
2. merges `kit-upstream/main` into it in a temporary worktree, removes every
   path outside `crates/base`, and commits with the default message,
3. merges `vendor/gpui-component` into the current branch, moves files that
   upstream added under `crates/base` to `crates/gpui_base`, accepts new files
   that git already placed under `crates/gpui_base` (`UA` with only upstream's
   side, identical to the vendor file), and commits with the default message if
   nothing else conflicts.

It exits 0 when the merge is committed or there was nothing new, 2 when
conflicts in `crates/gpui_base` are left with the merge in progress, and 1 on
any other error. It also exits 2 when `cargo metadata` fails after the merge,
which usually means a missing workspace key. On 2, resolve what it lists, run
`cargo metadata --format-version 1 >/dev/null`, `git add` everything, and
`git commit --no-edit`. Push `vendor/gpui-component` together with the branch.

Both histories must be complete (no shallow fetch). If upstream moves
`crates/base`, stop and ask the owner.

- Conflicts on the fork changes above: take upstream's side, then reapply the
  fork change.
- A conflict reported under `crates/base` instead of `crates/gpui_base` means
  rename detection lost a file the fork changed heavily. Resolve it into
  `crates/gpui_base` and leave nothing under `crates/base`.
- Compile errors: a missing `corner_radii` field is fork change 1, a missing
  workspace key is the manifest rule above, anything else from GPUI is fork
  change 2.

Verification is `script/verify`
([post-merge verification](#post-merge-verification-mandatory)); it covers
`gpui-base` on the host and on the Apple targets.

## Automated daily sync

A scheduled Claude Code cloud agent runs this once a day in a Linux sandbox.

1. **Skip when nothing relevant changed.** `script/sync-upstream` does this:
   with `BASE=$(git merge-base HEAD upstream/main)`, if
   `git diff --quiet $BASE upstream/main -- crates assets Cargo.toml rust-toolchain.toml rustfmt.toml clippy.toml .cargo .config`
   succeeds, it stops without merging.
2. **Merge** with `script/sync-upstream` on a work branch, keeping its default
   merge message (`Merge remote-tracking branch 'upstream/main'`). On exit 2,
   resolve what it lists as in [Merge procedure](#merge-procedure); fixes made
   during the merge go into the merge commit. New upstream crates are added to
   `members` only if they are Apache-2.0.
3. **Verify** with `script/verify`. It type-checks the Apple crates without
   any Apple SDK through `DOCS_RS=1`. Errors there are real failures.
4. **Land on `main` directly** only if all of these hold:
   - no content conflict (`UU`/`AA`) outside the root `Cargo.toml`/`Cargo.lock`,
     and no hand edit to source beyond the mechanical steps of the merge
     procedure (e.g. fixing code that auto-merged but no longer compiles),
   - every Linux check passes,
   - no license decision was needed (no new non-Apache crate, no new copyleft
     dependency),
   - no file the fork modified that upstream also changed (the list
     `script/sync-upstream` prints) is in a platform crate that could not be
     compiled in step 3.
5. **Otherwise ask for review**: commit the merge as far as it got, push it to
   `claude/upstream-sync-<YYYY-MM-DD>`, leave `main` untouched, and notify the
   owner. The run's final report (Korean) lists the upstream range, each
   conflict and how it was resolved, failing or unverified checks, and notes
   for the fork change log in `studio-docs/gpui/`.

The same run then follows gpui-component, on top of `main` as it stands after
the steps above (never on the review branch):

1. **Merge** with `script/sync-gpui-base` on a work branch
   ([Merging gpui-base](#merging-gpui-base)). If it reports both steps up to
   date, stop. On exit 2, resolve the conflicts as described there; fixes made
   during the merge go into the merge commit.
2. **Push `vendor/gpui-component`** to `origin` (a non-force fast-forward)
   whatever happens next, so the next run starts from it.
3. **Verify** with `script/verify`.
4. **Land on `main` directly** only if all of these hold:
   - `script/sync-gpui-base` exited 0, or its only conflicts were
     `ContentMask` literals resolved as fork change 1,
   - no hand edit beyond fork change 1 and new workspace keys copied from
     upstream (fork change 2 needs review),
   - every check passes.
5. **Otherwise ask for review** as in step 5 above, on
   `claude/upstream-sync-<YYYY-MM-DD>-gpui-base`.
