#!/usr/bin/env bash
# Scan the code of every language with Opengrep. `.semgrepignore` has the paths it skips.
#
# Usage: scripts/opengrep-scan.sh <output.json> [base-commit]
# With a base commit, only the findings that are not in that commit are reported.
# Needs `opengrep` on PATH: https://github.com/opengrep/opengrep/releases
set -euo pipefail

OUTPUT=$1
BASE_COMMIT=${2:-}
RULES_DIR=${OPENGREP_RULES_DIR:-${TMPDIR:-/tmp}/opengrep-scan-rules}

# The rules are downloaded and not copied into this repository, because of their licenses:
# - njsscan-rules, LGPL-3.0: the rules of njsscan 1.0.1.
# - opengrep-rules, LGPL-2.1 with the Commons Clause: free to use here, but do not sell it or ship
#   it in a product.
fetch_rules() {
  local dir=$RULES_DIR/$1 repo=$2 commit=$3
  if [ "$(git -C "$dir" rev-parse HEAD 2>/dev/null || true)" = "$commit" ]; then return; fi
  mkdir -p "$dir"
  git -C "$dir" init --quiet
  git -C "$dir" fetch --quiet --depth 1 "$repo" "$commit"
  git -C "$dir" checkout --quiet --force FETCH_HEAD
}
fetch_rules njsscan https://github.com/ajinabraham/njsscan.git \
  4137df39e743e07e912a31ca7dab19633f40324a
fetch_rules opengrep-rules https://github.com/opengrep/opengrep-rules.git \
  f1d2b562b414783763fd02a6ed2736eaed622efa

rules=$RULES_DIR/rules
rm -rf "$rules"
mkdir "$rules"

# The njsscan rules are for JavaScript only, so add TypeScript to them. `good` finds security
# controls and not issues.
cp -R "$RULES_DIR/njsscan/njsscan/rules/semantic_grep" "$rules/njsscan"
rm -r "$rules/njsscan/good"
find "$rules/njsscan" -name '*.yaml' -exec \
  perl -pi -e 's/^( *)- javascript$/$1- javascript\n$1- typescript/' {} +

# Only the security rules, not the ones for style or correctness.
mkdir "$rules/opengrep"
for language in c javascript rust typescript; do
  cp -R "$RULES_DIR/opengrep-rules/$language" "$rules/opengrep/"
done
find "$rules/opengrep" -type f ! -exec grep -q 'category: security' {} \; -delete

# Rules that are off, because they match common, safe code.
disabled_rules=(
  detect-non-literal-fs-filename # each fs call with a variable
  detect-non-literal-regexp      # each RegExp with a variable
  detect-redos                   # ESLint finds unsafe regular expressions
  generic_error_disclosure       # the build removes the logs
  html-in-template-string        # each template string with "<"
  insecure-object-assign         # each Object.assign with a variable
  node_insecure_random_generator # each Math.random(), most of them need no security
  node_timing_attack             # each "===" with a secret, the effect on us is small
  path-join-resolve-traversal    # each path.join with a parameter; njsscan has a more exact rule
  prohibit-jquery-html           # each method with the name html()
  regex_dos                      # ESLint finds unsafe regular expressions
  unsafe-dynamic-method          # each call such as log[level]()
)
for rule in "${disabled_rules[@]}"; do
  grep -rlE "^ *- id: $rule\$" "$rules" | while read -r file; do
    # Remove the rule up to the next one, and the file when it has no other rule.
    perl -0pi -e "s/^( *)- id: $rule\n.*?(?=^\1- id: |\z)//msg" "$file"
    grep -q -- '- id: ' "$file" || rm "$file"
  done
done

# A slow rule can need more than 25 s for a large file. With the default limits (5 s, 3 time-outs
# for each file) such a file gets almost no scan.
args=(--taint-intrafile --timeout 120 --timeout-threshold 0 --json-output="$OUTPUT" \
  --config "$rules")
for pattern in '*.js' '*.jsx' '*.mjs' '*.cjs' '*.ts' '*.tsx' '*.mts' '*.cts' '*.rs' '*.c' '*.cc' \
  '*.cpp'; do
  args+=("--include=$pattern")
done
if [ -n "$BASE_COMMIT" ]; then args+=(--baseline-commit "$BASE_COMMIT"); fi

opengrep scan "${args[@]}" .
