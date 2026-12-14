# Changelog

All notable changes to `fp-ctl` (the `fpostctl` binary) are listed here.
Releases are tagged `fpostctl-vX.Y.Z`.

## [Unreleased]

### Added

- The commands `init` (guided, can resume), `config check`, `update`,
  `rollback`, `versions`, `status`, `logs`, `start`, `stop`, `restart`, `run`,
  `snapshot`, `snapshots` and `restore`.
- `fpostctl` with no command on a terminal opens a menu (update, status, logs,
  snapshot, restore, rollback, restart). Without a deployment it offers `init`.
- `--host <ssh target>` runs the command with `fpostctl` on that server over
  `ssh -t` and warns when the two versions differ.
- `update` takes a snapshot, pulls the new image while the old version keeps
  serving, then restarts. It waits up to 180 s for the container to be healthy,
  then up to 60 s for `/healthz` to answer on every host. If either fails it
  rolls back to the snapshot on its own. `update --check` exits 10 when a newer
  version exists.
- `rollback` puts back the snapshot of the last update and then waits up to
  60 s for `/healthz` on every host, as `update` does. Restoring includes the
  configuration, byte for byte.
- `status` and `versions` warn when an update did not finish.
