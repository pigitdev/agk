# AGK development tasks. Run `just` to list them.
# CI runs these same recipes, so a green `just check` here should be green there.

set shell := ["bash", "-euo", "pipefail", "-c"]
set positional-arguments

ast_grep_version := "0.43.0"
host := `rustc -vV | sed -n 's/^host: //p'`

# List the recipes.
default:
    @just --list --unsorted

# Install the pinned Rust toolchain and ast-grep.
setup: install-ast-grep
    rustup toolchain install

# Install the ast-grep version CI uses.
install-ast-grep:
    npm install --global @ast-grep/cli@{{ast_grep_version}}

# Run every check CI runs, in CI's order.
check: fmt-check lint clippy clippy-wasm test deps

# Format the workspace.
fmt:
    cargo fmt --all

# Fail if any file isn't formatted.
fmt-check:
    cargo fmt --all -- --check

# Test the ast-grep rules against their examples, then scan the workspace.
lint:
    ast-grep test
    ast-grep scan

# Rewrite the ast-grep rule snapshots after changing a rule or its examples.
lint-snapshots:
    ast-grep test --update-all

# Start a new ast-grep rule with its example file: `just lint-new rust-no-foo`.
lint-new id:
    #!/usr/bin/env bash
    set -euo pipefail
    rule="lints/rules/{{id}}.yml"
    tests="lints/tests/{{id}}.yml"
    [[ ! -e "$rule" ]] || { echo "$rule already exists" >&2; exit 1; }
    printf '%s\n' \
        'id: {{id}}' \
        'language: Rust' \
        'severity: error' \
        'message: Say what is wrong in one sentence.' \
        'note: Say how to fix it.' \
        'rule:' \
        '  pattern: TODO' > "$rule"
    printf '%s\n' \
        'id: {{id}}' \
        'valid:' \
        "  - 'fn f() {}'" \
        'invalid:' \
        "  - 'fn f() {}'" > "$tests"
    echo "Wrote $rule and $tests. Add valid and invalid examples, then run just lint-snapshots."

# Lint with Clippy on the host target.
clippy:
    cargo clippy --workspace --all-features --all-targets --locked -- -D warnings

# Lint the crates that also build for WebAssembly.
clippy-wasm:
    cargo clippy --workspace --all-features --all-targets --locked --target wasm32-unknown-unknown -- -D warnings

# Run the tests. Extra arguments go to cargo test: `just test -p agk-tui`.
test *args:
    cargo test --workspace --all-features --locked "$@"

# Fail if a Pocopine crate crept back into the dependency graph.
deps:
    #!/usr/bin/env python3
    import json, subprocess, sys
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--locked"]))
    members = set(metadata["workspace_members"])
    offenders = [package["id"] for package in metadata["packages"]
                 if package["id"] not in members
                 and (package["name"].startswith("pocopine")
                      or "mambisi/pocopine" in (package["source"] or "").lower())]
    if offenders:
        sys.exit("Unexpected Pocopine dependencies: " + ", ".join(offenders))

# Run the agk CLI from source: `just run models --provider qwen`.
run *args:
    cargo run --locked -p agenkitty --bin agk -- "$@"

# Open the TUI from source in a workspace (default: this one).
tui path=".":
    cargo run --locked -p agenkitty --bin agk -- tui --path {{quote(path)}}

# Install agk from this checkout into ~/.cargo/bin, or $CARGO_INSTALL_ROOT/bin. `just install dist` builds it the way releases are built.
install profile="release":
    cargo install --locked --force --path crates/agenkitty --bin agk --profile {{profile}}
    @echo "Installed $(command -v agk || echo agk): $(agk --version 2>/dev/null || echo 'add the install folder to PATH')"

# Remove the agk that `just install` put in place.
uninstall:
    cargo uninstall agenkitty --bin agk

# Print the workspace version that a release tag must match.
version:
    @sed -n '/^\[workspace\.package\]/,/^\[/{s/^version = "\(.*\)"/\1/p;}' Cargo.toml

# Build agk for a target with the dist profile and pack it in dist/.
package target=host:
    #!/usr/bin/env bash
    set -euo pipefail
    version="$(just version)"
    cargo build --locked --profile dist -p agenkitty --bin agk --target {{target}}
    name="agk-v${version}-{{target}}"
    stage="target/package/${name}"
    rm -rf "$stage"
    mkdir -p "$stage" dist
    cp "target/{{target}}/dist/agk" README.md LICENSE-MIT LICENSE-APACHE "$stage/"
    tar -C target/package -czf "dist/${name}.tar.gz" "$name"
    (cd dist && shasum -a 256 "${name}.tar.gz" > "${name}.tar.gz.sha256")
    echo "dist/${name}.tar.gz"

# Remove build output and packaged releases.
clean:
    cargo clean
    rm -rf dist
