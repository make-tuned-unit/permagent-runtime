# Mesh model runner for Apple Silicon

Two Macs can each contribute fifteen layers of the same SmolLM2 135M model to a verified Agora room. The Mac that starts a prompt runs rank 0. The Mac that accepts runs rank 1. Rank 0 tokenizes the chosen prompt and decodes the answer. Rank 1 sees intermediate activations. Use material you are willing to share with the other participant. The connection code grants access to your local runner from the app origin you choose. It expires when you stop the process.

## Managed installation

On each Apple Silicon Mac, open Terminal. You need native arm64 Python 3.12 on your PATH and approximately 2 GiB of free disk space for installation. The installer downloads the Python dependencies and the 269 MB pinned model. It stores them in `~/Library/Application Support/Permagent/MeshStage/managed`.

```sh
python3.12 -B "/Applications/Permagent.app/Contents/Resources/mesh-stage/install_stage.py" install
```

You can choose another directory inside your Library by adding `--install-dir "$HOME/Library/Application Support/MyMeshStage"` before `install` and using the same option before `start`. Repeating the install command checks and reuses a working installation. You can interrupt it with Control-C and retry. Installation leaves the runner stopped.

The installed guide is at `/Applications/Permagent.app/Contents/Resources/mesh-stage/README.md`. If you moved the app, use its actual path. In a source checkout, use `scripts/mesh-stage/install_stage.py`.

## Manual installation

Use these commands if you prefer to maintain the virtual environment and model yourself.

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
3. Run the managed start command below on the initiating Mac. Use `--role rank1` on the accepting Mac and use the exact app origin displayed on each Mac. The browser companion may display a different origin.

```sh
python3.12 -B "/Applications/Permagent.app/Contents/Resources/mesh-stage/install_stage.py" start \
  --role rank0 --app-origin 'tauri://localhost'
```

If you installed manually, start the runner directly. In a source checkout, use `scripts/mesh-stage/runner.py`.

```sh
runner_home="$HOME/Library/Application Support/Permagent/MeshStage"
"$runner_home/venv/bin/python" "/Applications/Permagent.app/Contents/Resources/mesh-stage/runner.py" \
  --model-dir "$runner_home/model" --role rank0 --app-origin 'tauri://localhost'
```

4. Enter the printed connection code in the form **on the same Mac**. Reconnect the verified room after changing the roster or compute permissions. The initiating user selects a fresh prompt. The other participant accepts the individual job.
5. Stop the runner with Control-C. A stopped or expired job releases its private attention cache. Weights stay in your Library for future sessions.

The runner compares the model and tokenizer with their pinned hashes at startup. It serves one job at a time on loopback, on port 39841 for rank 0 or 39842 for rank 1. Each job allows up to 512 prompt tokens and 64 output tokens for up to two minutes. Group enrollment and chat transcripts are managed by Command Center. The model is small and can give inaccurate answers. [Model card](https://huggingface.co/HuggingFaceTB/SmolLM2-135M-Instruct)

## Cancelling a request

Either participant can cancel. Each app asks its own runner to drop the job's attention cache. If an app exits before that request arrives, the runner expires the job independently. A model step already in progress can finish computing, but the runner discards its result if the lease has expired. The model weights remain loaded while the runner is running.

If the app cannot confirm cleanup, stop the local runner with Control-C, restart it and reconnect with the new code. Send a fresh request for approval. The runner remembers cancelled job IDs for the lifetime of the original grant, including a cancellation received before the start request.
