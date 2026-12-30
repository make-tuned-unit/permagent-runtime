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

1. **Before an upgrade of `permagent.db`**: When its schema version is below the one the program needs, a numbered *pre-migration copy* is taken before the first upgrade step. The daemon does this when it starts, and a Terminal program when it opens the database first. A copy for the same upgrade from the last 20 hours is used instead of a new one. If the copy fails (no space, or a folder that cannot be listed), the upgrade runs without it and the log says so.
2. **Startup**: If the newest snapshot of a database is older than 20 hours (or absent), a snapshot is taken before the database is opened. For the three Brain databases this is the only copy before a Spectral migration, so it can be up to 20 hours old.
3. **Hourly scheduler**: A background loop ticks every hour and snapshots any database whose newest snapshot is older than 20 hours. Dev restarts within the window are a no-op.
4. **On demand**: "Back up now" in Settings, or `POST /api/backups/run`.

## Where backups are stored

```
~/.permagent/backups/
  brain/     memory-20260609T080000Z-daily.db
             graph-20260609T080000Z-daily.db
             recognition-20260609T080000Z-daily.db
  spectral/  permagent-20260609T080000Z-daily.db
             permagent-20260609T080000Z-premigration-0001-v55-to-v64.db
```

The time in a name is UTC. In a pre-migration copy, `0001` counts up through all of these copies, `v55` is the schema version inside it, and `v64` is the version the upgrade leads to. The number says which copy came first, because a clock can be wrong. Settings does not list these copies.

## Rotation policy

Each database keeps:

- the first and the newest snapshot of today;
- the newest snapshot in each of the two latest days that have one;
- the oldest snapshot in each of two ISO weeks and two calendar months.

Days go by the clock of this Mac, weeks and months by UTC. A snapshot that several rules keep counts once. That is at most six files, and a seventh for one day. If the clock of this Mac ran ahead for a while, there can be one more.

Pre-migration copies are kept apart from these. For the latest two upgrades, the first copy stays, and the first one at the lowest other version. The newest copy stays too, and so do the first one after the newest daily and the first one of today. That is at most six files, and a seventh for one day. Copies for a version above the running program's come on top, and are not deleted by it.

This follows one database. If you put another `permagent.db` in its place, the clean copy of that second one can be deleted. Copy a file that you want to keep for good to another folder.

## Disk safety

Before each snapshot, free space on the destination volume is checked via `statvfs` (queries the actual macOS Data volume, not the sealed system volume). The snapshot is skipped if free space is less than 1.5x the source database file size, or if the backup folder cannot be listed.

## Snapshot mechanism

Startup uses SQLite’s online backup API. Scheduled and manual snapshots use **VACUUM INTO** to compact each copy. Both methods include committed WAL data. Each snapshot is written to a `.tmp` file first, integrity-checked with `PRAGMA integrity_check`, synced to the disk, then atomically renamed into place. If a check fails, the `.tmp` file is deleted and the log says so.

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

Never copy a snapshot over a database while the old `-wal` file is beside it. SQLite takes that file for a part of whatever database it finds there, and writes pages of the old one into the clean copy, without an error. So the old files move aside first.

1. Quit the desktop app and every `permagent` in a Terminal window, and stop the daemon:
   ```sh
   launchctl unload ~/Library/LaunchAgents/ai.permagent.daemon-watchdog.plist
   launchctl unload ~/Library/LaunchAgents/ai.permagent.daemon.plist
   ```
   The first line stops the watchdog, which can start the daemon again. If you have none, it only prints an error.

   Then ask whether a program still has the database open. For a Brain database, give the path of that file.
   ```sh
   lsof ~/.permagent/spectral/permagent.db
   ```
   This must print nothing. If it lists a program, quit that and ask again. A daemon that does not stop by itself ends with `pkill -f permagentd`.

2. Choose the file to restore. The names give the time in UTC. This lists the copies with the time of this Mac (for the Brain, `backups/brain`):
   ```sh
   ls -lT ~/.permagent/backups/spectral
   ```
   - **After a failed upgrade**, take a pre-migration copy: of those from the version you come from to the version you wanted (`v55-to-v64` in the example above), the one with the lowest number. Later ones can already hold steps that failed.
   - **If you went back to the older program after a failed upgrade, worked with it, and then tried again**, go by the times, not by the numbers. Take the newest copy, numbered or daily, from before the first try after that work changed anything: the one that this try took as it started, or an earlier one. It takes none of its own if there is a numbered copy from the last 20 hours. What you did after the copy you choose is only in the files that you move aside.
   - **For anything else**, take the newest daily from before the damage.

   No copy has what was written after it was taken. The files that you move aside in the next step still do.

3. Move the old database and its side files aside, all of them, into a new folder:
   ```sh
   aside=before-restore-$(date +%Y%m%d-%H%M%S)
   cd ~/.permagent/spectral && mkdir "$aside" &&
   for file in permagent.db permagent.db-wal permagent.db-shm permagent.db-journal; do
     if [ -e "$file" ]; then mv "$file" "$aside"/ || break; fi
   done
   ls ~/.permagent/spectral
   ```
   No name that starts with `permagent.db` may be left in the list that this prints. If one is left, stop here.

   For a Brain database do the same in `~/.permagent/brain` with `memory.db`, `graph.sqlite` or `recognition.db`. Keep the folder until you have checked the restored database.

4. Copy the chosen file to the place of the old one. For example, `permagent.db` after a failed upgrade:
   ```sh
   cp -nv ~/.permagent/backups/spectral/permagent-20260609T080000Z-premigration-0001-v55-to-v64.db \
      ~/.permagent/spectral/permagent.db
   ```
   Or `memory.db` of the Brain:
   ```sh
   cp -nv ~/.permagent/backups/brain/memory-20260609T080000Z-daily.db \
      ~/.permagent/brain/memory.db
   ```
   With `-n` nothing is overwritten. If the command says `not overwritten` or fails, go back to step 3.

5. After a failed upgrade, install the older program or a repaired one before you go on. The one that failed would run the same upgrade again on the restored database.

6. Restart the daemon, and the watchdog if there is one:
   ```sh
   launchctl load -w ~/Library/LaunchAgents/ai.permagent.daemon.plist
   launchctl load -w ~/Library/LaunchAgents/ai.permagent.daemon-watchdog.plist
   ```
   Note: the first load after a restore may fail silently. If the daemon doesn't start, run `launchctl unload` then `launchctl load -w` again with a `sleep 2` between.

7. Verify by hitting the version endpoint:
   ```sh
   curl -s http://localhost:3001/api/version | jq .
   ```
   Use your own port if you have changed it. It only shows that the daemon runs. Open a chat or a note that you know as well.
