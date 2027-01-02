#!/bin/bash
# Copies of the library: main twice (the difference between them is the noise)
# and this branch.
set -euo pipefail
ver=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf _v; mkdir _v
git archive origin/main crates/xz-native | tar x -C _v; mv _v/crates/xz-native _v/base; cp -r _v/base _v/base2; rm -r _v/crates
cp -r crates/xz-native _v/cand
for v in base base2 cand; do
  rm -rf _v/$v/tests
  sed -i -e "s/^name = \"xz-native\"/name = \"xz-native-$v\"/" -e "s/^version.workspace = true/version = \"$ver\"/" \
    -e 's/^edition.workspace = true/edition = "2024"/' -e '/\.workspace = true/d' -e '/^readme/d' -e '/^\[lints\]/,$d' _v/$v/Cargo.toml
done
