# Binbin agent instructions

## Commit messages

Use Conventional Commits in the form `type: description`. Choose one type from `build`, `chore`, `ci`, `docs`, `feat`, `fix`, `perf`, `refactor`, `revert`, `style`, or `test`. Omit scopes, emoji, and `Co-authored-by` trailers.

## Publish a release

Use this runbook when asked to publish a version. [The release workflow](.github/workflows/release.yml) is the source of truth for CI, GHCR publishing, and GitHub release notes.

1. Switch to `main` with `git switch main` and run `git fetch origin --tags`. Check that `main` contains the intended commits and that `git merge-base --is-ancestor origin/main main` succeeds. Find the latest stable version from the remote tags, then apply the requested SemVer bump. Set `version` to the bare version and `tag="v$version"`. Confirm the tag is available locally and on `origin` before creating it.
2. Set `version` in `backend/Cargo.toml` and the `binbin` package entry in `backend/Cargo.lock`. Run `npm --prefix frontend version "$version" --no-git-tag-version --ignore-scripts` to update the frontend manifest and lockfile. Check the version diff and use [the local checks in the README](README.md#run-the-checks) as needed. Commit the four files as `chore: bump version to X.Y.Z`.
3. Tag the version-bump commit at `HEAD` and push `main` and the tag together. Pushing the tag starts GitHub Actions.

   ```sh
   git tag -a "$tag" -m "Release $tag" HEAD
   git push --atomic origin main "refs/tags/$tag"
   ```
