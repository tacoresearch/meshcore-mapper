#!/usr/bin/env bash
# Before publishing: search the repo for details that should not go public.
#
#   tools/prepublish-check.sh            # current files + the whole git history
#   tools/prepublish-check.sh --files    # current files only
#
# What to look for is read from .publish-check.local (git-ignored, because the list itself
# is sensitive): one extended regex per line, '#' for comments. See
# documentation/publishing.md for an example.
#
# Exit 0 = nothing found. Exit 1 = matches (listed), or the pattern file is missing.
set -uo pipefail

cd "$(git rev-parse --show-toplevel)" || exit 2
PATTERNS=.publish-check.local
MODE=all
[[ "${1:-}" == "--files" ]] && MODE=files

if [[ ! -f "$PATTERNS" ]]; then
    echo "No $PATTERNS file. Create it (see documentation/publishing.md) and run again." >&2
    exit 1
fi
if git ls-files --error-unmatch "$PATTERNS" >/dev/null 2>&1; then
    echo "STOP: $PATTERNS is tracked by git. Remove it from the repo first (git rm --cached)." >&2
    exit 1
fi

found=0
while IFS= read -r pat || [[ -n "$pat" ]]; do
    [[ -z "${pat// }" || "$pat" =~ ^[[:space:]]*# ]] && continue
    # current files (third-party vendor bundles excluded)
    hits=$(git grep -I -n -E -e "$pat" -- . ':!web/vendor' 2>/dev/null)
    if [[ -n "$hits" ]]; then
        found=1
        echo "== in current files: /$pat/"
        echo "$hits" | sed 's/^/   /' | cut -c1-160
    fi
    if [[ $MODE == all ]]; then
        hist=$(git log --all --format='%h' -G"$pat" -- . ':!web/vendor' 2>/dev/null | tr '\n' ' ')
        if [[ -n "${hist// }" ]]; then
            found=1
            echo "== in git history: /$pat/  commits: $hist"
        fi
    fi
done < "$PATTERNS"

# Images and other binary files can't be searched: list them for a manual look.
bins=$(git ls-files | grep -iE '\.(png|jpe?g|gif|webp|pdf|heic)$')
if [[ -n "$bins" ]]; then
    echo "== check by eye (images/PDFs can show locations, names, addresses):"
    echo "$bins" | sed 's/^/   /'
fi

if [[ $found -eq 0 ]]; then
    echo "No listed patterns found ($MODE)."
    exit 0
fi
echo
echo "Found listed details. Clean the files, and publish from a fresh repo (documentation/publishing.md)."
exit 1
