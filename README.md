# AGS GOG store

A store-type extension for AGS (adapter protocol 3, `roles = ["store"]`). GOG games join the
AGS library, Downloads and the game page like Steam and Epic games. MIT licensed. It drives
[heroic-gogdl](https://github.com/Heroic-Games-Launcher/heroic-gogdl) (GPL-3.0) as a separate
program and contains none of its code.

## How it works

- **Sign-in:** a `web_page` step to GOG's login. The adapter exchanges the returned code for
  tokens with curl (the code and tokens go to curl on stdin, never on its command line). The
  refresh token is kept in AGS's Secret Service through `secret.set`. gogdl's own auth file,
  `gogdl/auth.json` in the data folder (0600), is rewritten from that token whenever it is
  missing or expired, for example in a new data folder.
- **Library:** owned games from GOG's `account/getFilteredProducts`, every page, cached in
  `library.json`; games without a Linux or Windows build are left out. `store.sync` reads it
  again.
- **Jobs:** download, update, verify and repair (both `gogdl repair`), move, uninstall and
  import (`gogdl import`). AGS runs each one in its Downloads queue; the adapter's
  `job.plan` returns its own program with `--job <spec>`, which runs gogdl and turns gogdl's
  `Progress:` lines into progress frames. Installed games are recorded in `installed.json`.
- **Launch:** a Linux build runs its `start.sh`. A Windows build runs the primary task of its
  `goggame-<id>.info` with `compat: proton`.

## Files

| Path | What |
| --- | --- |
| `ags-extension.toml` | The manifest (protocol 3, store). |
| `tools.lock` | gogdl v1.4.0 pinned by URL and SHA-256, per arch. |
| `scripts/fetch-tools.sh` | Downloads the pinned tools and refuses a hash mismatch. |
| `scripts/stage.sh` | The source build's stage step: adapter, assets and the pinned gogdl. |
| `assets/` | GOG.com mark from Simple Icons (CC0), drawn white. The mark is a trademark of CD PROJEKT. |
| `scripts/test-package.sh` | A package tree with the fake gogdl, for tests. |
| `tests/fixtures/` | A fake curl over GOG replies, a fake gogdl and `contract.json`. |

## Tests

No network and no real account: a fake `curl` answers with fixture replies in the shape of
GOG's, and a fake `gogdl` plays back gogdl's output.

```bash
cargo test
# The AGS checker and the AGS store contract (from an AGS checkout):
scripts/test-package.sh /tmp/gog-pkg && mkdir -p /tmp/gog-data
PATH=$PWD/tests/fixtures/bin:$PATH <ags>/target/debug/ags-extension-check /tmp/gog-pkg /tmp/gog-data
AGS_STORE_EXTENSION_REPO=$PWD cargo test -p ags-host --test host_daemon \
  extension_store::a_store_extension_repository   # run in the AGS checkout
```

## Not yet checked against the real GOG

The fixtures are written in the shape of GOG's replies and gogdl's output, not recorded from a
real session. A first real sign-in, install, launch and uninstall with the owner must confirm:
the auth file layout gogdl expects, whether `update` and `repair` take the game folder as
`--path`, and `gogdl info` and `import` output fields. The art comes from GOG's public games
API (`api.gog.com/v2/games/<id>`, no token): `boxArtImage` is the cover, `galaxyBackgroundImage`
(else `backgroundImage`) the hero, plus `icon` and `logo`. Its fixtures are trimmed real replies.
