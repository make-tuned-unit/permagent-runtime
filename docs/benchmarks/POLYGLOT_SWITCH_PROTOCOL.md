# Alternate local repair deployment

We saw no complete solves with the original Qwen first proposals or same-model repairs. This subsequent development study tests a different second worker on the exact same 34 frozen user requests, including previous code and test feedback. Setup checks used a synthetic square function. The study covers one language and one revision. No task is held out.

Use the recorded CLI, Ollama version, temperature zero and compact proposal recipe. Change the second deployment to local Gemma 4 E4B QAT with the reasoning effort set to none. The CLI's model-specific system prompt differs. Compare deployment configurations. Raw token counts use each model's own tokenizer. Do not treat differences as a direct dollar or compute comparison.

Run every exercise once in alphabetical order with a 180-second generation limit per task. Preserve interrupted slots. Count missing, malformed or timed-out attempts as failures. No additional generations. Grade the entire extracted module with the same macOS sandbox and pristine unittest fixtures. Include the original compact call plus this alternate call in totals. Never charge the same-model comparison arm to the alternate workflow. Unknown usage means unknown cost. Report both configurations' complete solves, exact repeated sources, all call usage and a two-sided exact McNemar comparison. Inspect passing code for signs of test manipulation.

The full original run, comparator and alternate answers must be replayable without contacting a model. Results are local evidence about a fixed second worker after failure. The production router does not select either configuration in this experiment.
