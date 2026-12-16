#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Regenerates po/grustyfm.pot from the sources and merges it into every catalogue
# listed in po/LINGUAS. Run it after adding or changing a user-visible string.
#
# Requires: gettext (xgettext, msgcat, msgmerge) and xtr (`cargo install xtr`).
#
# There is deliberately no POTFILES.in. The list of files to scan is derived instead:
# the Rust side from the module graph, which xtr walks from the crate root — a file no
# `mod` declaration reaches is not compiled either, so the graph cannot go stale — and
# the blueprint side from a glob. A hand-maintained list would be one more thing to
# forget, and forgetting it loses translations silently.

set -euo pipefail

cd "$(dirname "$0")/.."

DOMAIN=grustyfm
VERSION=$(sed -n '0,/^version = /s/^version = "\(.*\)"/\1/p' Cargo.toml)
POT=po/$DOMAIN.pot

if ! command -v xtr >/dev/null; then
    echo "xtr not found. Install it with: cargo install xtr" >&2
    exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Both halves are extracted without a header and given the same hand-written one, so
# that msgcat sees two identical headers and keeps one. Left to themselves the tools
# emit headers differing in their timestamps and placeholder fields, and msgcat then
# keeps both, wrapped in "#-#-#-#-#" conflict markers — a header no PO editor reads
# correctly. The header is prepended before the merge rather than after, because msgcat
# refuses to read a headerless file once it contains a non-ASCII byte: with no
# Content-Type it cannot know the encoding.
cat > "$work/header.pot" <<EOF
# Translation template for GrustyFM.
# Copyright (C) $(date +%Y) GrustyFM contributors
# This file is distributed under the same license as the $DOMAIN package.
#
#, fuzzy
msgid ""
msgstr ""
"Project-Id-Version: $DOMAIN $VERSION\\n"
"Report-Msgid-Bugs-To: \\n"
"POT-Creation-Date: $(date +'%Y-%m-%d %H:%M%z')\\n"
"PO-Revision-Date: YEAR-MO-DA HO:MI+ZONE\\n"
"Last-Translator: FULL NAME <EMAIL@ADDRESS>\\n"
"Language-Team: LANGUAGE <LL@li.org>\\n"
"Language: \\n"
"MIME-Version: 1.0\\n"
"Content-Type: text/plain; charset=UTF-8\\n"
"Content-Transfer-Encoding: 8bit\\n"

EOF

# Rust: xtr understands the tr! macro and Rust's own lexical rules (raw strings,
# lifetimes), which xgettext's C parser does not.
xtr --omit-header src/main.rs -o "$work/rust.body"
cat "$work/header.pot" "$work/rust.body" > "$work/rust.pot"

# Blueprint: xgettext has no .blp mode, but the markup is close enough to C for its C
# scanner — `_("…")` and `C_("ctx", "…")` are exactly C call syntax and `//` is a C
# comment. Extracting from the .blp directly rather than from compiled .ui files keeps
# the source references pointing at a file that a translator can actually open, with
# real line numbers.
#
# The one rule this imposes on the markup: string literals must use double quotes.
# Blueprint also accepts 'single quotes', which the C scanner would read as a character
# literal and choke on.
#
# Its own header is written and then cut off, rather than left out with --omit-header:
# without one xgettext takes the output for ASCII and drops every character that is not,
# so "Find Files…" came out as "Find Files". The header is the first entry, up to the
# first blank line.
mapfile -t blueprints < <(find src -name '*.blp' | sort)
xgettext --language=C --from-code=UTF-8 \
    --keyword=_ --keyword=C_:1c,2 \
    -o "$work/blp.full" "${blueprints[@]}"
awk 'body { print } /^$/ { body = 1 }' "$work/blp.full" > "$work/blp.body"
cat "$work/header.pot" "$work/blp.body" > "$work/blp.pot"

# The desktop file: its Name, Comment and Keywords, which `make install` merges back
# with `msgfmt --desktop`. Its header is cut off as the markup's is.
xgettext --language=Desktop --from-code=UTF-8 \
    -o "$work/desktop.full" data/*.desktop.in
awk 'body { print } /^$/ { body = 1 }' "$work/desktop.full" > "$work/desktop.body"
cat "$work/header.pot" "$work/desktop.body" > "$work/desktop.pot"

# The metainfo: its name, summary and description, merged back by `make` with msgfmt's
# XML mode. gettext's own rules for metainfo (metainfo.its) say what is translated.
xgettext --from-code=UTF-8 -o "$work/metainfo.full" data/*.metainfo.xml.in
awk 'body { print } /^$/ { body = 1 }' "$work/metainfo.full" > "$work/metainfo.body"
cat "$work/header.pot" "$work/metainfo.body" > "$work/metainfo.pot"

msgcat --sort-by-file -o "$POT" \
    "$work/rust.pot" "$work/blp.pot" "$work/desktop.pot" "$work/metainfo.pot"
echo "$POT: $(grep -c '^msgid "' "$POT") entries, $(grep -c '^msgid_plural' "$POT") of them plural"

while read -r lang; do
    lang=${lang%%#*}
    lang=$(echo "$lang" | tr -d '[:space:]')
    [ -n "$lang" ] || continue

    po=po/$lang.po
    if [ -f "$po" ]; then
        msgmerge --update --backup=none --quiet "$po" "$POT"
    else
        msginit --no-translator --locale="$lang" --input="$POT" --output-file="$po"
    fi
    printf '%s: ' "$po"
    msgfmt --statistics --check --output-file=/dev/null "$po"
done < po/LINGUAS
