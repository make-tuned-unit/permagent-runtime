# Database snapshots and whole-profile recovery

## Automated database snapshots

| Database | Path | Owner |
|----------|------|-------|
| memory.db | `~/.permagent/brain/memory.db` | Spectral Brain (knowledge graph) |
| graph.sqlite | `~/.permagent/brain/graph.sqlite` | Spectral Brain graph |
| recognition.db | `~/.permagent/brain/recognition.db` | Spectral Brain recognition |
| permagent.db | `~/.permagent/spectral/permagent.db` | SessionStorage (sessions, tasks, recipes) |

Attachments, file-based settings, and local credentials are covered by the separate cold profile backup below.

## When backups run

1. **Startup (pre-migration)**: If the newest snapshot of a database is older than 20 hours (or absent), a snapshot is taken *before* any schema migration runs. This guarantees a pre-migration snapshot on every daemon version change.
   - `permagent.db` is snapshotted before `SessionStorage::pool_clone()` triggers lazy schema migration.
   - `memory.db` is snapshotted before `Brain::builder().build()` triggers Spectral auto-migration.
2. **Hourly scheduler**: A background loop ticks every hour and snapshots any database whose newest snapshot is older than 20 hours. Dev restarts within the window are a no-op.

## Where backups are stored

```
~/.permagent/backups/
  brain/     memory-20260609T080000Z-daily.db
  spectral/  permagent-20260609T080000Z-daily.db
```

## Rotation policy

Each database keeps the newest snapshot in each of two days and the oldest snapshot in each of two ISO weeks and two calendar months. A snapshot spanning multiple retention bands counts once.

## Disk safety

Before each snapshot, free space on the destination volume is checked via `statvfs` (queries the actual macOS Data volume, not the sealed system volume). The snapshot is skipped if free space is less than 1.5x the source database file size.

## Snapshot mechanism

Startup uses SQLite’s online backup API. Scheduled and manual snapshots use **VACUUM INTO** to compact each copy. Both methods include committed WAL data. Each snapshot is written to a `.tmp` file first, integrity-checked with `PRAGMA integrity_check`, then atomically renamed into place. Failed integrity checks delete the `.tmp` file and log an error.

## API endpoints (authenticated)

- `GET /api/backups` — List all snapshots with timestamp, tier, size, and integrity status.
- `POST /api/backups/run` — Force an immediate snapshot of each database. Returns per-DB result. Use this before any Spectral pin bump or data migration.

## Cold whole-profile recovery

On the same machine, `permagentd profile-backup DIRECTORY` captures the entire profile directory, including all four databases and their SQLite sidecars, session uploads, Inbox files, configuration, Brain identity, file-based credentials, and existing backup history. The archive contains plaintext credentials inside an owner-only directory. Choose a trusted encrypted destination with space for the profile. The OS keychain, files outside the profile, and external targets of symlinks remain on their original volumes.

For a standard desktop installation, the executable is `/Applications/Permagent.app/Contents/MacOS/permagentd`. Use that path if `permagentd` is unavailable on your shell path.

1. Quit the desktop app, stop the daemon and any CLI workers using the profile, and keep them stopped during the copy. The current daemon holds a profile lock while serving.
2. Run `permagentd profile-backup /Volumes/Encrypted/permagent-dec-03`. Supply a new directory name outside the profile. The command publishes the archive and its SHA-256 manifest together after the copy finishes.
3. To recover, stop the same processes and move any existing profile directory aside. For the default profile, use `mv ~/.permagent ~/.permagent.before-restore` with a fresh destination name. Keep this copy until you finish verification.
4. Run `permagentd profile-restore /Volumes/Encrypted/permagent-dec-03`. Recovery verifies the archive and installs it at the original profile path. Existing attachment and project paths still resolve there. If you set `PERMAGENT_PATH_ROOT` for the backup, use the same value during recovery.
5. Start Permagent, open a saved project and download a restored attachment.

## Manual database restore procedure

1. Stop the daemon:
   ```sh
   launchctl unload ~/Library/LaunchAgents/ai.permagent.daemon.plist
   # If the daemon is still running:
   pkill -f permagentd
   sleep 2
   ```

2. Copy the snapshot over the live database:
   ```sh
   # Example: restore brain/memory.db from a specific snapshot
   cp ~/.permagent/backups/brain/memory-20260609T080000Z-daily.db \
      ~/.permagent/brain/memory.db

   # Example: restore spectral/permagent.db
   cp ~/.permagent/backups/spectral/permagent-20260609T080000Z-daily.db \
      ~/.permagent/spectral/permagent.db
   ```

3. Restart the daemon:
   ```sh
   launchctl load -w ~/Library/LaunchAgents/ai.permagent.daemon.plist
   ```
   Note: the first load after a restore may fail silently. If the daemon doesn't start, run `launchctl unload` then `launchctl load -w` again with a `sleep 2` between.

4. Verify by hitting the version endpoint:
   ```sh
   curl -s http://localhost:PORT/api/version | jq .
   ```
