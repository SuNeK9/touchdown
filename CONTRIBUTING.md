# Contributing

Thank you for helping. Small, focused pull requests are easiest to review. For a larger change, open an issue first so nobody works in vain.

## Your first change

1. Pick a [good first issue](https://github.com/deepvariance/touchdown/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22). Each one says where to look, what should happen and when it is done.
2. Leave a comment, so nobody does the same work twice. Take at most two at a time, so that others find something too. There are no bounties.
3. Fork the repository on GitHub, clone your fork, and make a branch: `git switch -c my-change`.
4. Run the quick test that the issue names before you change anything. It should pass. The first run of `cargo test -p touchdown-brain` took under 10 seconds and 200 MB on a recent Mac.
5. Make the change and its test, push your branch and open the pull request. Open it early if you are stuck, and ask there.

On your first pull request the automatic tests wait until one of us has read the change and starts them. You do not have to do anything. Everybody whose change is merged is named in the changelog.

No Rust? Try Touchdown [in WSL](https://github.com/deepvariance/touchdown/issues/13) or [in an editor](https://github.com/deepvariance/touchdown/issues/14) and tell us what went wrong, or [write a benchmark task](https://github.com/deepvariance/touchdown/issues/15) in Python. That helps just as much.

You may use a coding agent. Read and understand every line before you send it, and run the tests yourself.

## Set up

You need [Rust](https://rustup.rs) 1.88 or newer, git and a C compiler. On a Mac, `xcode-select --install` brings git and the compiler. On Debian and Ubuntu: `sudo apt install git build-essential bubblewrap python3`. Some tests need python3. Without it they are skipped, and `cargo test` names each of them.

On Windows, please work [in WSL](docs/windows.md). Without it, most of Touchdown does not build. The crate `touchdown-brain` does, and that is enough for tasks that end with `cargo test -p touchdown-brain`. One test there, `detects_more_test_tools`, fails on Windows because of the `\\` in a path. Write in the pull request what you ran, and our checks on GitHub run the rest.

```sh
cargo build
cargo test --workspace
cargo run -- doctor
```

`doctor` shows a ✗ for the model provider. That is fine, you need none to work on the code. Tests use a fake model server, so they need no key and cost nothing. All of this took under two minutes on a recent Mac and needs about 2 GB of disk. `cargo clean` gives that back.

## Before you open a pull request

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
node --test packaging/*.test.mjs   # only if you changed packaging/
```

- Add a test for what you change.
- When users will notice the change, update the docs and add one line at the end of the "Unreleased" list in [CHANGELOG.md](CHANGELOG.md), without an empty line around it.
- Read [AGENTS.md](AGENTS.md) for the rules of this code and [docs/architecture.md](docs/architecture.md) for how it fits together.
- Changes to `safety.rs`, `sandbox.rs`, `redact.rs` or `trust.rs` need a test that shows the attack being stopped.
- New dependencies need a reason, and a licence that fits Apache 2.0.

## Benchmarks

Results from other computers, models and tasks are very welcome, also when Touchdown loses. Say which versions, model and number of runs you used. A new task is a folder in `bench/tasks` with `goal.txt`, `project/` (its tests must fail) and `solution/` (its tests must pass). For now, tasks use Python and `unittest`, because `bench/compare.py` runs only those.

Making a release is described in [docs/releasing.md](docs/releasing.md).

## Licence

Contributions are accepted under the [Apache License 2.0](LICENSE).
