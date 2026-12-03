# Mesh model runner for Apple Silicon

Two Macs can each contribute fifteen layers of the same SmolLM2 135M model to a verified Agora room. The Mac that starts a prompt runs rank 0. The Mac that accepts runs rank 1. Rank 0 tokenizes the chosen prompt and decodes the answer. Rank 1 sees intermediate activations. Use material you are willing to share with the other participant. The connection code grants access to your local runner from the app origin you choose. It expires when you stop the process.

## Install the model and runtime on each Mac

These commands assume Python 3.12. They install the dependencies and the 269 MB pinned weights in your own Library. Run them once on each participating Mac.

```sh
runner_home="$HOME/Library/Application Support/Permagent/MeshStage"
mkdir -p "$runner_home"
python3.12 -m venv "$runner_home/venv"
"$runner_home/venv/bin/pip" install mlx==0.32.5 mlx-lm==0.32.2 safetensors==0.8.0 ml-dtypes==0.5.4
"$runner_home/venv/bin/hf" download mlx-community/SmolLM2-135M-Instruct \
  --revision 422de227b90002f443a21a58b1087f6ee7632731 \
  --include config.json tokenizer.json tokenizer_config.json special_tokens_map.json model.safetensors \
  --local-dir "$runner_home/model"
```

## Connect to the Agora

1. In your verified group's compute settings, the group owner grants compute eligibility to each device. On each Mac, the device holder opts in locally.
2. Open **Model runner on this device → Start a runner**. Copy the app origin displayed there.
3. Run the command below on the initiating Mac. On the other Mac use `--role rank1`. Substitute the displayed app origin when using the browser companion. If working from a source checkout, the script is in `scripts/mesh-stage/`.

```sh
runner_home="$HOME/Library/Application Support/Permagent/MeshStage"
"$runner_home/venv/bin/python" "/Applications/Permagent.app/Contents/Resources/mesh-stage/runner.py" \
  --model-dir "$runner_home/model" --role rank0 --app-origin 'tauri://localhost'
```

4. Enter the printed connection code in the form **on the same Mac**. Reconnect the verified room after changing the roster or compute permissions. The initiating user selects a fresh prompt. The other participant accepts the individual job.
5. Stop the runner with Control-C. A stopped or expired job releases its private attention cache. Weights stay in your Library for future sessions.

The runner compares the model and tokenizer with their pinned hashes at startup. It serves one job at a time on loopback, on port 39841 for rank 0 or 39842 for rank 1. Each job allows up to 512 prompt tokens and 64 output tokens for up to two minutes. Group enrollment and chat transcripts are managed by Command Center. The model is small and can give inaccurate answers. [Model card](https://huggingface.co/HuggingFaceTB/SmolLM2-135M-Instruct)
