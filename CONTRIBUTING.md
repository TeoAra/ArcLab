# Contributing to ArcLab

Thank you for helping. These rules keep the project usable by people who were not in
the room when a change was made.

## Language

Everything is in English: code, comments, documentation, commit messages, issues and
launcher output.

## Evidence before fixes

A change that alters behaviour (rendering, timing, stability) comes with a measurement
that shows the problem and a second one that shows the change fixed it. Plausible ideas
that were not measured cost every tester a run of the title.

- Prefer a test that reproduces the behaviour (a GPU test on the B580 for driver
  behaviour, a unit test for a format) over a run of the title.
- Before asking someone to run the title with a change, say what each possible outcome
  will mean.
- Record what was measured: driver version, scene, output and internal resolution,
  pipeline cache state, frame timings (frame, CPU preparation, GPU, copies), how the run
  ended (exit code, device removal), and how many runs.
- When something is ruled out, write it down with the run that ruled it out, so nobody
  tries it again.

## Assets

Never commit game files, decrypted executables, shader dumps, captures, memory dumps,
screenshots of game content or logs with personal paths. `.gitignore` blocks the usual
ones; check `git status` before committing.

## Code

- `cargo fmt --all`, `cargo clippy --workspace --all-targets` with no warnings,
  `cargo test --workspace` passing.
- Readers of file formats and title data never panic on malformed input: they return
  an error. Add a test that feeds damaged input.
- Comments say why, and what was measured, not what the next line does.
- Unsafe code states its safety argument in a `// SAFETY:` comment.

## Commits

One logical change per commit. The first line is a short imperative summary; the body
says why, and what was measured.

## License

By contributing you agree that your contribution is licensed under the GNU General
Public License, version 3 or later. If you bring in code from another GPL project,
keep its copyright notices and name the source in the commit message and in
[CREDITS.md](CREDITS.md).
