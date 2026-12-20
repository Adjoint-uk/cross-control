# cross-control: rules for agents

Adjoint's maintainers keep shared agent rules in [Adjoint-uk/adjoint-ops `AGENTS.md`](https://github.com/Adjoint-uk/adjoint-ops/blob/main/AGENTS.md) (private) and report status in its `STATUS.md`. If you can't read it, this file and `CONTRIBUTING.md` are enough. This file wins for work in this repo.

## Working here

- Rust workspace in `crates/`. Read `README.md` first, then `DESIGN.md`.
- Before pushing, run what CI runs:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace -- -D warnings`
  - `cargo test --workspace`
- Add a `CHANGELOG.md` entry. Architecture decisions go in `docs/adr/`.
- Branch per task, one PR per issue, `Closes #N` in the body. Commits: short, imperative, no `Co-Authored-By` trailers.
- PRs auto-merge once CI passes unless they touch a path in `.github/CODEOWNERS` (workflows, agent rules, legal text and the like): those wait for the maintainer.
- No secrets, and nothing from any employer or client.
