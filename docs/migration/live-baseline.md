# Live coding baseline

The native CLI at `c346bb1` ran the four cases in [live-bench](../../xtask/src/bench.rs) three times per model. Each task started a new CLI process, directory and profile. The model server stayed running. The results support testing further with capable coding models before a stable release.

| Task | Qwen3 0.6B passes | Median ms | Qwen3 1.7B passes | Median ms |
| --- | ---: | ---: | ---: | ---: |
| Arithmetic operator | 0/3 | 2076 | 0/3 | 2877 |
| Inclusive boundary | 3/3 | 755 | 0/3 | 1904 |
| Rename constant | 3/3 | 1100 | 3/3 | 1813 |
| Exact answer without edits | 0/3 | 847 | 0/3 | 702 |
| Total | 6/12 | | 3/12 | |

These are repeated trials of four synthetic tasks on macOS ARM64. Timing includes model inference, process startup and applicable checks, including unsuccessful attempts. Results cannot predict general coding performance. All 24 runs preserved the adjacent file and created no unexpected workspace files. Incorrect replacement targets failed closed. A read-only answer with the correct number embedded in prose failed the explicit output format. No generated code ran.

## Rust follow-up on December 19, 2026

The same four cases ran three times on macOS ARM64 with the Qwen3 0.6B Q4_0 model and the release binary. Each case used two model requests, with no tool failures or retries. The benchmark prompts, expected bytes, adjacent-file checks and success criteria were unchanged. FIXO now performs an explicitly requested initial read on a single approved target through the regular tool pipeline. It also removes simple affirmative wrappers from integer-only answers.

| Task | Passes | Median ms |
| --- | ---: | ---: |
| Arithmetic operator | 3/3 | 439 |
| Inclusive boundary | 3/3 | 639 |
| Rename constant | 3/3 | 550 |
| Exact answer without edits | 3/3 | 374 |

These are repeated runs on four known tasks. They measure the combined model and CLI behavior. They do not measure general coding ability or accuracy on unfamiliar repositories.

Groq's `openai/gpt-oss-20b` also completed the three edits with byte-for-byte checks and returned the requested integer in an interactive terminal. The file for the read-only prompt was named `size.rs`. These were manual checks in a disposable workspace with an unlocked session, separate from the automated trials. A project review exposed a rejected tool call after directory listings. The regression test now checks that the final text-only review uses bounded excerpts without carrying forward tool messages.

## Project verification follow-up

A follow-up on macOS used disposable source copies of `itoa` 1.0.18 and `ryu` 1.0.23. In `itoa`, a request for the exact value of `EXP` returned `19` locally. The `/evidence` command checked `src/lib.rs:233`. The same lookup, keyboard selection and drafting during a simulated slow reply were exercised at 48 and 110 columns in a pseudoterminal.

For `ryu`, the test changed the value of the `NAN` constant from `"NaN"` to `"nan"` and reproduced a failure in `d2s_test::test_basic`. With Groq’s `openai/gpt-oss-20b`, the original repair prompt encountered a rate limit. Later trials exhausted six tool calls or produced a rejected tool call. A more specific prompt naming the expected and actual values and the constant succeeded in two replies (3,869 input and 286 output tokens). The edited file matched the original byte for byte, including after undo and redo. The upstream library and integration tests passed 11 tests for `itoa` and 46 for `ryu`, with one ignored by the suite. This was a planted regression. After the stream fix, a high-effort retry of the original prompt recovered from a rejected call but hit HTTP 429. A low-effort run with the same prompt recovered, made the single correction and passed the byte comparison and upstream tests. Groq reported 4,013 input and 216 output tokens across two replies, excluding unreported attempts. The run took 14 seconds including a rate-limit wait. This single comparison does not establish which setting works better in general.

Across three new `live-bench` trials, all nine edits passed with two local Qwen3 0.6B requests each. The three integer lookups ran locally with zero requests. Count those separately when comparing model performance. No general accuracy percentage can be inferred from these checks.

## Reproduction

Use llama.cpp build 10450 (`ece963f41`) with one of the following GGUF files. Check the SHA-256 before loading it.

- [Qwen3 0.6B](https://huggingface.co/ggml-org/Qwen3-0.6B-GGUF) `Qwen3-0.6B-Q4_0.gguf` · `da2572f16c06133561ce56accaa822216f2391ef4d37fba427801cd6736417d4`
- [Qwen3 1.7B](https://huggingface.co/ggml-org/Qwen3-1.7B-GGUF) `Qwen3-1.7B-Q4_K_M.gguf` · `d2387ca2dbfee2ffabce7120d3770dadca0b293052bc2f0e138fdc940d9bc7b5`

Use `qwen3-small` for the first file or `qwen3-medium` for the second. Start the server with the chosen file and alias.

```sh
llama-server -m "$MODEL_FILE" --host 127.0.0.1 --port 18976 -a "$ALIAS" \
  --reasoning off --temp 0 -s 19 -c 8192 -np 1 -n 384 --no-webui --no-slots
```

Follow [the benchmark instructions](README.md#live-coding-benchmark) with the matching alias. Use a clean shell with no provider keys. The OpenAI-compatible API was used for the table. A separate Anthropic-compatible local trial with the 1.7B model passed one of four. The hosted Zen model catalog returned live results, but hosted inference returned HTTP 429. Hosted availability and model accuracy need independent validation.
