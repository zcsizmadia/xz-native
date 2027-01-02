#!/bin/bash
# Copies of the library: main twice (the difference between them is the noise),
# older commits of this branch, and the current one.
set -euo pipefail
ver=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf _v; mkdir _v
take() { mkdir _v/t; git archive "$2" crates/xz-native | tar x -C _v/t; mv _v/t/crates/xz-native "_v/$1"; rm -r _v/t; }
take base origin/main; take base2 origin/main
take c1 0bdc5845dec5a667c609ae703b141bcc9aacd053
take c2 5c322b731c934c0a06b2097a426f636ee4c9e931
cp -r crates/xz-native _v/cand
for v in base base2 c1 c2 cand; do
  rm -rf _v/$v/tests
  sed -i -e "s/^name = \"xz-native\"/name = \"xz-native-$v\"/" -e "s/^version.workspace = true/version = \"$ver\"/" \
    -e 's/^edition.workspace = true/edition = "2024"/' -e '/\.workspace = true/d' -e '/^readme/d' -e '/^\[lints\]/,$d' _v/$v/Cargo.toml
done
