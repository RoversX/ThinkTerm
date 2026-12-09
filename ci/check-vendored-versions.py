#!/usr/bin/env python3
"""Warn when a library vendored under deps/ is behind its upstream's newest release.

ThinkTerm builds OpenSSL (deps/openssl-src), libssh (deps/libssh-rs-sys) and the
tailscale-rs crates (deps/tailscale-rs) from source it carries itself. Upstream
fixes security bugs in new releases, and nothing else tells us one is out:
openssl-src once stopped publishing the 3.5 line, and the OpenSSL it built went
on being 3.5.4 while 70 published CVEs affected it.

OpenSSL and libssh are compared with the newest MAJOR.MINOR.* tag of their
upstream repository on GitHub: the series they are kept on. tailscale-rs is
compared with the newest release of the `tailscale` crate in the crates.io
index, as its copies come from there. Pre-releases do not count. Prints a
GitHub Actions ::warning:: for each one behind and exits 0, or 1 with --strict.
A version this script cannot read counts as behind. A check that cannot reach
GitHub or crates.io says so and never fails.

Usage: python3 ci/check-vendored-versions.py [--strict]
The GITHUB_TOKEN environment variable, when set, is sent to the GitHub API.
"""

import json
import os
import re
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def annotation(message):
    """`message` made safe for a GitHub Actions workflow command."""
    return message.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def openssl_version():
    """The vendored source's own version (openssl/VERSION.dat), which is what is
    built; a crate version (Cargo.toml) that says otherwise is warned about."""
    text = (ROOT / "deps/openssl-src/openssl/VERSION.dat").read_text()
    fields = dict(re.findall(r"^(MAJOR|MINOR|PATCH)=(\d+)$", text, re.M))
    version = tuple(int(fields[part]) for part in ("MAJOR", "MINOR", "PATCH"))
    manifest = (ROOT / "deps/openssl-src/Cargo.toml").read_text()
    match = re.search(r'^version = "\d+\.\d+\.\d+\+(\d+)\.(\d+)\.(\d+)"', manifest, re.M)
    crate = tuple(int(part) for part in match.groups()) if match else None
    if crate != version:
        print(
            annotation(
                "::warning::deps/openssl-src/Cargo.toml names OpenSSL "
                f"{'.'.join(map(str, crate)) if crate else '(no version)'}, but its source is "
                f"{'.'.join(map(str, version))}: bump the crate's version as PATCHES.txt says."
            )
        )
    return version


def libssh_version():
    text = (ROOT / "deps/libssh-rs-sys/vendored/CMakeLists.txt").read_text()
    match = re.search(r"^project\(libssh VERSION (\d+)\.(\d+)\.(\d+)[\s)]", text, re.M)
    return tuple(int(part) for part in match.groups())


def tailscale_version():
    """The version of the vendored `tailscale` crate, which the other copied
    crates share (PATCHES.txt)."""
    text = (ROOT / "deps/tailscale-rs/tailscale/Cargo.toml").read_text()
    match = re.search(r'^version = "(\d+)\.(\d+)\.(\d+)"', text, re.M)
    return tuple(int(part) for part in match.groups())


def tag_names(repository, prefix):
    request = urllib.request.Request(
        f"https://api.github.com/repos/{repository}/git/matching-refs/tags/{prefix}",
        headers={"Accept": "application/vnd.github+json", "User-Agent": "thinkterm-ci"},
    )
    token = os.environ.get("GITHUB_TOKEN")
    if token:
        # Not passed on to wherever a redirect points.
        request.add_unredirected_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(request, timeout=30) as response:
        return [ref["ref"].rsplit("/", 1)[-1] for ref in json.load(response)]


def newest_in_series(names, prefix, major, minor):
    pattern = re.compile(re.escape(f"{prefix}{major}.{minor}.") + r"(\d+)")
    patches = [int(match[1]) for match in map(pattern.fullmatch, names) if match]
    return (major, minor, max(patches)) if patches else None


def github_series(repository, prefix):
    """Where it looks, and a function giving the newest release of `current`'s
    MAJOR.MINOR series among the tags of `repository` and how to say what was
    compared with."""

    def newest(current):
        series = f"{current[0]}.{current[1]}"
        names = tag_names(repository, f"{prefix}{series}.")
        found = newest_in_series(names, prefix, current[0], current[1])
        if found is None:
            raise LookupError(f"no {series}.x release tag")
        return found, f"the newest {series}.x release"

    return f"{repository} on GitHub", newest


def crates_index(crate):
    """Where it looks, and a function giving the newest release of `crate` in the
    crates.io sparse index, not yanked and not a pre-release, and how to say what
    was compared with."""

    def newest(_current):
        request = urllib.request.Request(
            f"https://index.crates.io/{crate[:2]}/{crate[2:4]}/{crate}",
            headers={"User-Agent": "thinkterm-ci"},
        )
        with urllib.request.urlopen(request, timeout=30) as response:
            entries = [json.loads(line) for line in response.read().decode().splitlines() if line]
        versions = [
            tuple(int(part) for part in entry["vers"].split("."))
            for entry in entries
            if not entry.get("yanked") and re.fullmatch(r"\d+\.\d+\.\d+", entry["vers"])
        ]
        if not versions:
            raise LookupError(f"no release of the {crate} crate")
        return max(versions), f"the newest release of the {crate} crate"

    return "the crates.io index", newest


# name, where it lives, how to read its version, where upstream's newest is
# looked for and how
LIBRARIES = [
    ("OpenSSL", "deps/openssl-src", openssl_version, github_series("openssl/openssl", "openssl-")),
    ("libssh", "deps/libssh-rs-sys", libssh_version, github_series("libssh/libssh-mirror", "libssh-")),
    ("tailscale-rs", "deps/tailscale-rs", tailscale_version, crates_index("tailscale")),
]


def main():
    strict = "--strict" in sys.argv[1:]
    behind = 0
    for name, path, read_version, (source, find_newest) in LIBRARIES:
        try:
            current = read_version()
        except Exception as err:  # a layout this script does not know: say so
            print(annotation(f"::warning::could not read the version of {name} in {path}: {err!r}"))
            behind += 1
            continue
        shown = ".".join(map(str, current))
        try:
            newest, compared = find_newest(current)
        except Exception as err:  # the network, rate limits, no release: say so, do not fail
            print(
                annotation(
                    f"::warning::could not check {name} {shown} in {path} against {source}: {err}"
                )
            )
            continue
        if newest > current:
            behind += 1
            print(
                annotation(
                    f"::warning::{name} in {path} is {shown}; {'.'.join(map(str, newest))} is out. "
                    f"New releases carry security fixes: update it as {path}/PATCHES.txt says."
                )
            )
        else:
            print(f"{name} {shown} in {path} is {compared}.")
    return 1 if strict and behind else 0


if __name__ == "__main__":
    sys.exit(main())
