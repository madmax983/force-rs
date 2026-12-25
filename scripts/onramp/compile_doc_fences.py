#!/usr/bin/env python3
"""Doc-fence CI: one gate so no Rust code block in the repo's Markdown can rot.

Two jobs:

  audit    Every ```rust fence in every tracked .md file must be owned by a
           harness (this script, or one of the onramp scripts listed in
           OTHER_HARNESSES) or sit under an EXEMPT path with a reason. A new
           page with Rust in it fails CI until someone decides how it is
           checked. `rust,ignore` is refused outside IGNORE_ALLOWED.

  compile  `cargo check` every fence on the PAGES below against the
           workspace crates. A fence with `fn main` compiles as-is. Any
           other fence becomes the body of
           `async fn run(client: ForceClient<ClientCredentials>)`, after a
           per-fence preamble that supplies only what the page says the
           reader brings (credentials, an engine, a URL). rustdoc-style
           hidden lines (`# foo`) are un-hidden first.

Rustdoc examples are covered separately: `cargo test --doc` runs them, and
scripts/onramp/check_rustdoc_fences.py refuses `ignore` fences.

Usage:
    python3 scripts/onramp/compile_doc_fences.py audit
    python3 scripts/onramp/compile_doc_fences.py compile
"""
from __future__ import annotations

import re
import shutil
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
OUT = REPO / "target" / "onramp" / "doc_fences_project"

# Opening fence: ```rust, ```rust,no_run, ```rust,ignore, ... Matches only at
# line start so a fence quoted inside a doc comment (`/// ```) is not a fence.
FENCE = re.compile(r"^```(rust[\w,]*)[ \t]*\n(.*?)^```", re.S | re.M)

# page -> {fence index (1-based): preamble}. Index 0 is the default for any
# fence on that page without its own entry.
PAGES: dict[str, dict[int, str]] = {
    # Fence 2 (`fn main`) is also built by compile_readme_snippets.sh.
    "docs/guide/01-getting-started.md": {},
    "crates/force/examples/README.md": {
        1: 'let client_id = "id"; let client_secret = "secret"; '
        'let my_domain_url = "https://example.my.salesforce.com";',
        3: 'let id = force::types::SalesforceId::new("001000000000001AAA")?;',
        0: 'let soql = "SELECT Id, Name, Industry FROM Account";',
    },
    "crates/force-lake/README.md": {},
    "crates/force-marketingcloud/README.md": {},
    "crates/force-pubsub/README.md": {
        2: "let handler = force_pubsub::PubSubHandler::connect(client.session(), "
        "force_pubsub::PubSubConfig::default()).await?; "
        "let event: force_pubsub::PubSubEvent<serde_json::Value> = "
        "force_pubsub::PubSubEvent::KeepAlive { latest_replay_id: None };",
        3: "let handler = force_pubsub::PubSubHandler::connect(client.session(), "
        "force_pubsub::PubSubConfig::default()).await?;",
    },
    "crates/force-sync/README.md": {
        0: "let engine: force_sync::SyncEngine<force::auth::ClientCredentials> = todo!(); "
        'let harvest_url = "postgres://localhost/harvest";',
    },
}

# Markdown owned by an existing onramp script (see .github/workflows/ci.yml).
OTHER_HARNESSES: dict[str, str] = {
    "README.md": "compile_readme_snippets.sh (every fence is a full program)",
    "docs/guide/02-choosing-an-auth-flow.md": "compile_auth_flow_fragments.sh",
    "docs/guide/03-operations.md": "compile_operations_fragments.sh",
    "docs/guide/06-upgrading.md": "compile_upgrade_fragments.sh",
    "docs/guide/surfaces/": "compile_surface_fragments.py",
    "skills/": "check_skill.py (agent skill fences)",
}

# Paths whose Rust is deliberately not compiled. Each needs a reason.
EXEMPT: dict[str, str] = {
    "docs/adr/": "decision records are frozen history and show rejected designs on purpose",
    "docs/plans/": "dated implementation plans, kept as written",
    "vendor/": "third-party source",
    "CLAUDE.md": "agent context, not reader docs; its API sketches are summaries",
    "CONTRIBUTING.md": "test and doc-comment templates that use crate-internal helpers",
}

# `rust,ignore` is allowed only here: old-shape "before" code that must not
# compile against the current crate.
IGNORE_ALLOWED = {"docs/guide/06-upgrading.md"}

# Fences that cannot compile, with the reason. Keep empty if you can.
SKIP: dict[tuple[str, int], str] = {}


def owner(rel: str, table: dict[str, str]) -> str | None:
    for key, why in table.items():
        if rel == key or (key.endswith("/") and rel.startswith(key)):
            return why
    return None


def tracked_markdown() -> list[str]:
    out = subprocess.run(
        ["git", "ls-files", "*.md"], cwd=REPO, capture_output=True, text=True, check=True
    ).stdout
    return sorted(out.split())


def cmd_audit() -> int:
    problems = []
    for rel in tracked_markdown():
        fences = FENCE.findall((REPO / rel).read_text())
        if not fences:
            continue
        if owner(rel, EXEMPT):
            continue
        if rel not in PAGES and not owner(rel, OTHER_HARNESSES):
            problems.append(f"{rel}: {len(fences)} rust fence(s) with no harness (add it to PAGES)")
        for i, (info, _) in enumerate(fences, 1):
            if "ignore" in info.split(","):
                if rel not in IGNORE_ALLOWED:
                    problems.append(f"{rel} fence #{i}: `{info}` hides the code from CI; make it compile")
            elif info != "rust" and rel not in PAGES:
                # The older onramp scripts match plain ```rust only.
                problems.append(f"{rel} fence #{i}: `{info}` is invisible to {owner(rel, OTHER_HARNESSES)}; use ```rust")
    for p in problems:
        print(f"FAIL  {p}")
    print(f"Audited Markdown rust fences: {len(problems)} problem(s).")
    return 1 if problems else 0


def unhide(body: str) -> str:
    """Rustdoc hides `# `-prefixed lines; compile them like rustdoc does."""
    return "\n".join(
        line[2:] if line.startswith("# ") else ("" if line == "#" else line)
        for line in body.splitlines()
    )


def has_items(body: str) -> bool:
    return re.search(r"^(pub )?(async )?fn \w", body, re.M) is not None


HEAD = "#![allow(unused, dead_code, unused_imports, unused_variables, unreachable_code, clippy::all)]\n"


def build() -> list[tuple[str, int, str]]:
    shutil.rmtree(OUT, ignore_errors=True)
    (OUT / "src" / "bin").mkdir(parents=True)
    units = []
    for rel, preambles in PAGES.items():
        for i, (info, raw) in enumerate(FENCE.findall((REPO / rel).read_text()), 1):
            if (rel, i) in SKIP:
                print(f"SKIP  {rel} fence #{i}: {SKIP[(rel, i)]}")
                continue
            body = unhide(raw)
            name = re.sub(r"\W", "_", rel.removesuffix(".md")).lower() + f"__{i}"
            if "fn main" in body:
                src = HEAD + body
            elif has_items(body):
                src = HEAD + body + "\nfn main() {}\n"
            else:
                pre = preambles.get(i, preambles.get(0, ""))
                src = (
                    HEAD
                    + "async fn run(client: force::client::ForceClient<force::auth::ClientCredentials>)"
                    + " -> Result<(), Box<dyn std::error::Error>> {\n"
                    + pre
                    + "\n"
                    + body
                    + "\nOk(())\n}\nfn main() {}\n"
                )
            (OUT / "src" / "bin" / f"{name}.rs").write_text(src)
            units.append((rel, i, name))
    (OUT / "Cargo.toml").write_text(
        f"""[package]
name = "doc-fences"
version = "0.0.0"
publish = false
edition = "2024"

[workspace]

[dependencies]
force = {{ path = "{REPO}/crates/force", features = ["all"] }}
force-pubsub = {{ path = "{REPO}/crates/force-pubsub" }}
force-lake = {{ path = "{REPO}/crates/force-lake", features = ["cdc"] }}
force-marketingcloud = {{ path = "{REPO}/crates/force-marketingcloud", features = ["soap"] }}
force-sync = {{ path = "{REPO}/crates/force-sync", features = ["durable"] }}
rustls = {{ version = "0.23", default-features = false, features = ["ring"] }}
tokio = {{ version = "1", features = ["full"] }}
anyhow = "1"
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"
futures = "0.3"
"""
    )
    return units


def cmd_compile() -> int:
    units = build()
    proc = subprocess.run(
        ["cargo", "check", "--bins", "--keep-going", "--message-format", "short", "--color", "never"],
        cwd=OUT,
        capture_output=True,
        text=True,
    )
    errors: dict[str, list[str]] = {}
    for line in proc.stderr.splitlines():
        m = re.match(r"src/bin/(\w+)\.rs:\d+:\d+: error(.*)", line)
        if m:
            errors.setdefault(m.group(1), []).append(m.group(2).strip())
    bad = 0
    for rel, i, name in units:
        if name in errors:
            bad += 1
            print(f"FAIL  {rel} fence #{i}")
            for e in errors[name]:
                print(f"        {e}")
    print(f"\nChecked {len(units)} Markdown rust fence(s): {bad} do not compile.")
    if proc.returncode != 0 and not errors:
        print(proc.stderr, file=sys.stderr)
        return 2
    return 1 if bad else 0


def main() -> int:
    cmd = sys.argv[1] if len(sys.argv) > 1 else ""
    if cmd == "audit":
        return cmd_audit()
    if cmd == "compile":
        return cmd_compile()
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main())
