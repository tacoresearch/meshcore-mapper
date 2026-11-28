# Publishing this repo

The repo is private and its documentation (especially `documentation/log/`) records real
details of one installation. Before making it public, remove them. This file names the
*kinds* of detail, never the values: the values live only in the git-ignored
`.publish-check.local`.

## What is private, and where it tends to appear

| Kind | Typical places |
|---|---|
| Home location (the listening pin, nearby place names) | deployment.md, logs, `tools/demo_db.py` |
| Home network: LAN addresses, host names, `root@` logins, SSH key file names | README, deployment.md, logs |
| Hardware serial numbers (USB serial of the radio) | deployment.md, logs |
| Personal names, usernames, file paths with a username, email addresses | logs |
| Other people on the mesh: their node names and messages | logs, test data |
| Screenshots: street maps, browser bookmarks, names in the window | `documentation/artifacts/` |

Not private: MeshCore public keys (broadcast over the air), the well-known "Public" channel
key, the default web password (it must be changed at first login, by design).

Already kept out of git by `.gitignore`: `data/` (databases, radio captures, demo data),
backups (`*.db.gz`), tiles, `.env`, `*.local.md`, `.publish-check.local`.

## The check

`tools/prepublish-check.sh` searches the current files and the whole git history for every
pattern in `.publish-check.local`, and lists images to look at by eye.

```bash
tools/prepublish-check.sh            # files + history
tools/prepublish-check.sh --files    # files only (what a fresh repo would contain)
```

`.publish-check.local` (git-ignored): one extended regex per line, `#` for comments. Example
with placeholders:

```
# home-area location
41\.12[0-9]
-?71\.98[0-9]
MyTown
# network
192\.168\.[0-9]+\.[0-9]+
myhypervisor
# personal
Users[\\/]myname
# other people
TheirNodeName
```

## Publishing: a fresh repo, not this one

Older commits already contain private details, and removing them from history would mean
rewriting history and force-pushing. Simpler and safer: keep this private repo as it is, and
publish a cleaned copy with new history.

1. Clean the current files: replace real values with placeholders (`<LAN-IP>`, `<host>`,
   `LAT,LON`), generalise or drop the daily logs, crop or remove screenshots.
2. `tools/prepublish-check.sh --files` until it finds nothing; look at every listed image.
3. Copy the tracked files into a new folder and start a new repository there:
   ```bash
   git archive --format=tar HEAD | (mkdir ../meshcore-mapper-public && cd ../meshcore-mapper-public && tar -xf -)
   cd ../meshcore-mapper-public
   git init -b main && git add -A && git commit -m "meshcore-mapper v1.0.0"
   ```
4. Run the check once more inside the new repo, then create the public GitHub repo and push.
