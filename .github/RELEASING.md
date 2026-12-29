# Releasing Necrod

Pushes to `main`, pull requests and manual runs test and build on Windows
and Linux. Only a **pushed version tag** can publish a GitHub Release.

1. Update the workspace version, lockfile, README and any affected notices.
   Keep the game data inventory in `notices/game-files.sha256` current.
2. Push the reviewed commit to `main` and check both jobs. Tag that exact
   commit using `v` followed by its Cargo version. For example, for version
   `0.1.1`, run `git tag -a v0.1.1 -m "Necrod v0.1.1" <commit>` followed by
   `git push origin refs/tags/v0.1.1`. Pushing the tag authorizes publication.
3. Check the release page for both server ZIPs, `SHA256SUMS.txt` and the
   generated notes. Versions below 1.0 and versions with a prerelease suffix
   are marked as GitHub pre-releases.

The tag run verifies all crate versions and runs both test suites. Each
platform packages its own executable, checks the extracted files against
the asset inventory and build, then starts, saves and restarts the server
from the extracted ZIP. The release job waits for both platforms.

For a transient failure, rerun the failed jobs on the original tag run.
Intermediate artifacts expire after one day. Rerun all jobs if needed.
Check for an incomplete draft before retrying an interrupted upload.
For a code change, use a new version and tag. Never move a published tag.
