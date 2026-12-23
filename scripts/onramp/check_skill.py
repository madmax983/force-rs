#!/usr/bin/env python3
"""Keep the agent skill in skills/force-rs/ in step with the crate.

Checks:
  1. SKILL.md frontmatter: `name` equals the folder name, `description` is
     1..1024 chars with no angle brackets (Agent Skills spec).
  2. Every relative link in the skill resolves to a file.
  3. Every feature in crates/force/Cargo.toml (except internal ones) is named in
     SKILL.md, and every feature-gated `client.<accessor>()` in
     crates/force/src/client/mod.rs appears in the SKILL.md surface table.
  4. Every ```rust fence in the skill compiles against the workspace crates
     (`cargo check`). A fence with `fn main` or `#[tokio::test]` is a whole
     file; any other fence is the body of an `async fn` that receives a
     built `client`. The stub values below are the ones the skill text tells
     the reader to supply.

Version pins in SKILL.md are checked by check_version_pins.sh.

Usage: python3 scripts/onramp/check_skill.py [--no-compile]
Exit status is nonzero on any failure.
"""
from __future__ import annotations

import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SKILL_DIR = REPO / "skills" / "force-rs"
SKILL_MD = SKILL_DIR / "SKILL.md"
CARGO = REPO / "crates" / "force" / "Cargo.toml"
CLIENT_MOD = REPO / "crates" / "force" / "src" / "client" / "mod.rs"
OUT = REPO / "target" / "onramp" / "skill_project"

# Features users never enable.
INTERNAL_FEATURES = {"default", "bench-internals"}

FENCE = re.compile(r"```rust\n(.*?)```", re.S)
LINK = re.compile(r"\]\(([^)\s]+)\)")
CFG_ACCESSOR = re.compile(
    r'#\[cfg\(feature = "(?P<flag>[a-z_]+)"\)\]'
    r"(?:\s*#\[[^\]]*\])*\s*"
    r"pub fn (?P<name>[a-z_]+)"
)

ALLOW = "#![allow(unused, dead_code, unused_imports, unused_variables, unused_mut, clippy::all)]\n"
HEAD = ALLOW + "use serde_json::json;\n"

# Values the skill says the reader supplies.
STUBS = """
let client_id = String::from("id");
let client_secret = String::from("secret");
let login_url = String::from("https://login.salesforce.com");
let redirect_uri = String::from("http://localhost:8080/callback");
let token_url = String::from("https://login.salesforce.com/services/oauth2/token");
let received_code = String::from("code");
let password = String::from("pw");
let security_token = String::from("tok");
let user_input = "Acme";
let file_bytes: Vec<u8> = vec![];
let content_document_id = force::types::SalesforceId::new("069000000000001AAA")?;
let account_id = force::types::SalesforceId::new("001000000000001AAA")?;
let records: Vec<force::api::soap::SObject> = vec![];
let auth = force::auth::ClientCredentials::new_production("id", "secret");
"""


def fail(msg: str, errors: list[str]) -> None:
    errors.append(msg)
    print(f"FAIL  {msg}")


def check_frontmatter(errors: list[str]) -> None:
    text = SKILL_MD.read_text()
    m = re.match(r"---\n(.*?)\n---\n", text, re.S)
    if not m:
        fail("SKILL.md has no YAML frontmatter", errors)
        return
    fields = dict(
        (k.strip(), v.strip()) for k, v in (line.split(":", 1) for line in m.group(1).splitlines() if ":" in line)
    )
    if fields.get("name") != SKILL_DIR.name:
        fail(f"frontmatter name {fields.get('name')!r} != folder {SKILL_DIR.name!r}", errors)
    desc = fields.get("description", "")
    if not 0 < len(desc) <= 1024:
        fail(f"description length {len(desc)} not in 1..1024", errors)
    if "<" in desc or ">" in desc:
        fail("description has angle brackets", errors)


def check_links(errors: list[str]) -> None:
    for md in sorted(SKILL_DIR.rglob("*.md")):
        for target in LINK.findall(md.read_text()):
            if re.match(r"[a-z]+://", target) or target.startswith("#"):
                continue
            path = (md.parent / target.split("#", 1)[0]).resolve()
            if not path.exists():
                fail(f"{md.relative_to(REPO)}: broken link {target}", errors)


def check_coverage(errors: list[str]) -> None:
    text = SKILL_MD.read_text()
    features = tomllib.loads(CARGO.read_text())["features"]
    for flag in sorted(features):
        if flag not in INTERNAL_FEATURES and f"`{flag}`" not in text:
            fail(f"feature `{flag}` is not named in SKILL.md", errors)
    table = "\n".join(line for line in text.splitlines() if line.startswith("|"))
    for m in CFG_ACCESSOR.finditer(CLIENT_MOD.read_text()):
        flag, name = m.group("flag"), m.group("name")
        if f"`client.{name}(" not in table or f"`{flag}`" not in table:
            fail(f"surface table has no row for `client.{name}()` (feature `{flag}`)", errors)


def build_project() -> list[tuple[str, str]]:
    shutil.rmtree(OUT, ignore_errors=True)
    (OUT / "src" / "bin").mkdir(parents=True)
    units = []
    for md in sorted(SKILL_DIR.rglob("*.md")):
        rel = md.relative_to(SKILL_DIR).with_suffix("")
        stem = re.sub(r"\W", "_", str(rel)).lower()
        for i, body in enumerate(FENCE.findall(md.read_text()), 1):
            name = f"{stem}__{i}"
            if "fn main" in body or "#[tokio::test]" in body:
                # `cargo check --bins` skips #[test] fns; drop the attribute so the body is type-checked.
                src = ALLOW + body.replace("#[tokio::test]", "") + ("" if "fn main" in body else "\nfn main() {}\n")
            else:
                src = (
                    HEAD
                    + "async fn run(client: force::client::ForceClient<force::auth::ClientCredentials>)"
                    + " -> anyhow::Result<()> {\n"
                    + STUBS
                    + body
                    + "\nOk(())\n}\nfn main() {}\n"
                )
            (OUT / "src" / "bin" / f"{name}.rs").write_text(src)
            units.append((f"{md.relative_to(REPO)} fence #{i}", name))
    (OUT / "Cargo.toml").write_text(
        f"""[package]
name = "skill-fragments"
version = "0.0.0"
publish = false
edition = "2024"

[workspace]

[dependencies]
force = {{ path = "{REPO}/crates/force", features = ["all", "username_password"] }}
force-pubsub = {{ path = "{REPO}/crates/force-pubsub" }}
force-marketingcloud = {{ path = "{REPO}/crates/force-marketingcloud", features = ["soap"] }}
tokio = {{ version = "1", features = ["full"] }}
anyhow = "1"
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"
futures = "0.3"
wiremock = "0.6"
"""
    )
    return units


def check_compile(errors: list[str]) -> int:
    units = build_project()
    cmd = ["cargo", "check", "--bins", "--keep-going", "--message-format", "short", "--color", "never"]
    proc = subprocess.run(cmd, cwd=OUT, capture_output=True, text=True)
    per_bin: dict[str, list[str]] = {}
    for line in proc.stderr.splitlines():
        m = re.match(r"src/bin/(\w+)\.rs:\d+:\d+: error(.*)", line)
        if m:
            per_bin.setdefault(m.group(1), []).append(m.group(2).strip())
    for label, name in units:
        for e in per_bin.get(name, []):
            fail(f"{label}: {e}", errors)
    if proc.returncode != 0 and not per_bin:
        print(proc.stderr, file=sys.stderr)
        fail("cargo check failed outside the fences", errors)
    return len(units)


def main() -> int:
    errors: list[str] = []
    check_frontmatter(errors)
    check_links(errors)
    check_coverage(errors)
    fences = 0 if "--no-compile" in sys.argv else check_compile(errors)
    print(f"\nskills/force-rs: {fences} rust fence(s) compiled, {len(errors)} problem(s).")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
