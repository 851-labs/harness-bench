These five TypeScript files under `ademark/replay` come unmodified from
[ADEMark's bench/replay directory](https://github.com/zqkra/ademark/tree/eb03592b4bd622a1a50d0f75c0cb9a7fd17ea2e6/bench/replay).
They are distributed under the [Apache License 2.0](ademark/LICENSE).
The Rust crate embeds them for local replay. The unused type-only import of
`ReplayRequestLog` is erased by Bun. The local host supplies a portable clock
instead of ADEMark's macOS clock. We use no cross-process timestamps from it.

When updating these files, review the upstream license and any notices, update
the revision in the crate and here, and run the real Codex smoke test.
