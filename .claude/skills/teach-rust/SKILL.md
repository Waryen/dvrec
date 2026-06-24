---
name: teach-rust
description: Teach the Rust in a file, line range, concept, or the current git diff as an interactive chat lesson for a TypeScript developer learning Rust. Use when the user runs /teach-rust, or asks to be taught/explained Rust code or a Rust concept in this repo.
---

# Teach Rust

Give an interactive, in-chat **lesson** on existing Rust code for a TypeScript
developer learning Rust. This skill *explains* code — it never edits files.

## 1. Determine the target

Read the argument the user passed to `/teach-rust`:

| Argument                         | Teach…                                                  |
| -------------------------------- | ------------------------------------------------------- |
| `path/to/file.rs`                | the whole file                                          |
| `path/to/file.rs:20-45`          | only lines 20–45 (read enough surrounding code for context) |
| a concept, e.g. `ownership`, `?` | that concept, grounded in real examples from this repo  |
| *(nothing)*                      | the Rust in the current `git diff` (see below)          |

**No argument → teach the current `git diff`:**

1. Run `git diff` (and `git diff --staged`) and find the changed Rust.
2. If there are Rust changes, teach those hunks — "here's what we just changed
   and the Rust behind it."
3. If there are **no** Rust changes, don't guess — ask: _"Which file, lines, or
   concept should I teach?"_

## 2. Teach it

- **Read the code first** with the Read tool. Never teach from memory.
- **Walk it top-down.** Give a one-line summary of what the code does, then go
  through it in reading order.
- **Lead with the Rust-specific concepts.** Spend your words on what has no
  direct TypeScript equivalent: ownership & borrowing (`&`, `&mut`, `move`),
  lifetimes, `?` / `Result` / `Option`, pattern matching (`match`, `if let`),
  traits, smart pointers (`Box`, `Rc`, `Arc`), iterators/closures. Skip what's
  obvious to any programmer.
- **Always relate to TypeScript.** For each concept, state the TS analogy *and*
  where the analogy breaks down (that gap is usually the lesson).
- **Explanation only — do not quiz.** Teach clearly and stop. End the lesson by
  inviting free-form follow-up: _"Ask me anything about this code."_
- **Do not modify any files.** This skill produces a chat lesson, not a diff.

## 3. Follow-ups

Answer follow-up questions in the same style: concept-first, TS analogy,
grounded in the actual code on screen. Offer to go deeper (`go deeper`) or move
to the next block when the user is ready.
