#!/bin/sh
# Developer helper: format, then expose the diff as both a build
# annotation and a committed patch that can be applied outside CI.
set -e
cargo fmt --all
git diff > fmt.patch || true
if [ -s fmt.patch ]; then
  echo "::error title=rustfmt::formatting changes available in fmt.patch"
fi
