#!/usr/bin/env python3
"""Fetch the rustfmt patch CI published as a build annotation and apply it.

CI cannot hand back artifacts (the blob host is unreachable here), but
build annotations are readable through the API. The workflow publishes
`base64(fmt.patch)` in one annotation titled `rustfmt.patch`;
this helper fetches it, decodes it, and applies it with `git apply`.
"""
import base64
import json
import subprocess
import sys

REPO = "AmirRanger149/tyTel"


def run(args):
    return subprocess.run(args, capture_output=True, text=True)


def latest_job():
    listing = run(["gh", "run", "list", "--limit", "1", "--json", "databaseId"])
    run_id = json.loads(listing.stdout)[0]["databaseId"]
    jobs = run(["gh", "api", f"repos/{REPO}/actions/runs/{run_id}/jobs"])
    return json.loads(jobs.stdout)["jobs"][0]["id"]


def patch_b64(job_id):
    result = run(
        [
            "gh",
            "api",
            f"repos/{REPO}/check-runs/{job_id}/annotations",
            "--jq",
            '.[] | select(.title == "rustfmt.patch") | .message',
        ]
    )
    messages = [line for line in result.stdout.splitlines() if line.strip()]
    return messages[-1] if messages else None


def main():
    job_id = latest_job()
    encoded = patch_b64(job_id)
    if not encoded:
        print("no rustfmt patch annotation for job", job_id)
        return 1
    patch = base64.b64decode(encoded)
    with open("/tmp/fmt.patch", "wb") as handle:
        handle.write(patch)
    check = run(["git", "apply", "--check", "/tmp/fmt.patch"])
    if check.returncode != 0:
        print("patch does not apply:", check.stderr[-2000:])
        return 1
    applied = run(["git", "apply", "/tmp/fmt.patch"])
    if applied.returncode != 0:
        print("apply failed:", applied.stderr[-2000:])
        return 1
    print("applied", len(patch), "bytes of rustfmt changes")
    return 0


if __name__ == "__main__":
    sys.exit(main())
