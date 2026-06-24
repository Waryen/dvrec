# dvrec

## Git usage

When committing, follow the Conventional Commits convention:

```
<prefix>(scope): short message
```

- **prefix** — the conventional commit type: `feat`, `fix`, `refactor`, `docs`, `chore`, `ci`, `style`.
- **scope** — the relevant module/area where the change happens (e.g. the component or module name).
- **short message** — a concise, imperative description of the change.

Example: when changing a variable in the `WindowPreview` module:

```
refactor(WindowPreview): change variable a to b
```

## Agent skills

### Issue tracker

Issues are tracked as GitHub Issues via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Default label vocabulary (needs-triage, needs-info, ready-for-agent, ready-for-human, wontfix). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `CONTEXT.md` + `docs/adr/` at the repo root. See `docs/agents/domain.md`.

### Teach Rust

Interactive Rust lessons for TypeScript developers. Invoke with `/teach-rust`
on a file, line range, concept, or (with no argument) the current `git diff`.
See `.claude/skills/teach-rust/SKILL.md`.
