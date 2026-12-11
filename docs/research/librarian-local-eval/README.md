# Synthetic local Librarian model evaluation

`run_eval.py MODEL_ID` compares only exact models already present in the
loopback Ollama `/api/tags` response. It refuses to run when any model is
already resident, never calls a pull endpoint, and sends fixed synthetic
memory descriptions one at a time to `127.0.0.1:11434`.

The request uses the checked-in Librarian system prompt, native JSON schema,
production sampling options, and streaming controls. The scorer mirrors the
Rust JSON parser's field and index normalization rules; read `RESULTS.md` for
semantic grading and limits. The candidate selection is separately checked
through the real production request/parser and an isolated synthetic saved
memory fixture by the coordinator.

```sh
python3 docs/research/librarian-local-eval/run_eval.py \
  'hf.co/openbmb/MiniCPM5-2B-GGUF:Q4_K_M'
```

Use `--fixture docs/research/librarian-local-eval/holdout.json` to replay the four predeclared holdout cases. A fixture is bounded to a
JSON list of at most eight cases. Each run writes a JSON receipt under
`evidence/`. Receipts contain synthetic inputs and model outputs. Do not add
personal memory text or copy user database rows into this directory. Check
memory headroom before every run and confirm `loaded_models_after_unload` is
empty.
