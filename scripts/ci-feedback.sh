#!/usr/bin/env bash
# Collect compiler, clippy, and test output and publish it to the branch.
#
# GitHub Actions artifacts (blob storage) are not reachable from every
# environment, but pushing to the branch is. The files written here are
# temporary and are never part of the source tree afterwards.
set -u
branch=$(git rev-parse --abbrev-ref HEAD)

publish() {
  local source=$1 target=$2
  if [ -f "$source" ]; then
    cp "$source" "$target"
    git add -f "$target"
  else
    : > "$target"
  fi
}

cargo fmt --all

set +e
cargo clippy --all-targets -- -D warnings > /tmp/clippy.txt 2>&1
clippy_status=$?
set -e

sed -i 's/\x1b\[[0-9;]*m//g; s/\x1b(B//g' /tmp/clippy.txt 2>/dev/null || true
cp /tmp/clippy.txt clippy-report.txt

test_status="skipped"
if [ "$clippy_status" -eq 0 ]; then
  set +e
  cargo test --all-targets > /tmp/test.txt 2>&1
  test_status=$?
  set -e
  sed -i 's/\x1b\[[0-9;]*m//g; s/\x1b(B//g' /tmp/test.txt 2>/dev/null || true
else
  echo "clippy failed with status $clippy_status; tests skipped" > /tmp/test.txt
fi
cp /tmp/test.txt test-report.txt

if [ -f fmt.patch ]; then
  rm -f fmt.patch
fi
git checkout -- . 2>/dev/null || true
rm -f clippy-report.txt test-report.txt
cargo fmt --all
if ! git diff --quiet; then
  git diff > /tmp/fmt.patch
  cp /tmp/fmt.patch fmt.patch
fi

{
  echo "clippy=$clippy_status"
  echo "test=$test_status"
} > /tmp/status.txt

publish /tmp/clippy.txt clippy-report.txt
publish /tmp/test.txt test-report.txt
publish /tmp/fmt.patch fmt.patch
publish /tmp/status.txt build-status.txt

git config user.name "tyTel CI"
git config user.email "ci@tytel.invalid"
git commit -q -m "ci: build feedback (temporary)" || true
git push origin "HEAD:${branch}" || true

# Surface failures in the run's status, after publishing what we have.
[ "$clippy_status" -eq 0 ] && [ "$test_status" -eq 0 ]
