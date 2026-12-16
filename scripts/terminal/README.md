# Permagent Terminal

Run the Permagent coding harness inside a Git checkout. Start with one model, or choose different models for planning, editing and review. The standalone CLI runs without the desktop app.

**Using the development archive?** See [preview verification](#build-a-development-preview). This local Apple silicon build uses an ad hoc signature. After verifying and extracting the archive, try a real repair without keys or a running model.

```sh
./permagent repair shipping.py check_shipping.py
```

The demo store charges shipping on a $50 order even though shipping should be free. The command should propose changing `>` to `>=`, check all three order amounts twice and leave both files untouched.

## Try it before installing

Use an Apple silicon Mac. Get **both** `permagent-macos-arm64.zip` and `permagent-macos-arm64.zip.sha256` from the **same** [Permagent release](https://github.com/make-tuned-unit/permagent-runtime/releases). Only releases listing both files offer this download. For a local build, follow [Build a development preview](#build-a-development-preview) below instead.

In a fresh folder containing the two release files, run

```sh
shasum -a 256 -c permagent-macos-arm64.zip.sha256 &&
  unzip permagent-macos-arm64.zip &&
  cd permagent-macos-arm64 &&
  shasum -a 256 -c SHA256SUMS &&
  codesign --verify --strict ./permagent &&
  ./permagent code --dry-run "Fix the failing pagination test"
```

If any step fails, stop. Use a fresh copy from the official release. A checksum detects damaged or changed bytes. Check the download source too. `BUILD.txt` lists the signing channel, macOS deployment target, package revision and executable digest.

The preview prints the launch command, folder, requested models and approval policy. It runs offline and skips project registration and credential checks. It cannot confirm that a model is available.

**Watch a verified edit** with Git and Python 3.9+ installed. From the extracted folder in Terminal, run

```sh
python3 -B demo.py
```

A test fails when 11 items at 10 per page produce one page. Scripted replies from a local server drive the real `permagent run` developer tools to read the file, make an edit and verify it. Inspect the diff and six independent checks. The demo uses a temporary repository and profile. Its macOS sandbox restricts CLI writes to the fixture and network connections to the local replay. It needs no credentials. If a surrounding sandbox blocks the demo, use Terminal directly.

This tests tool execution and verification. Model quality, routing quality and savings require separate live evaluations.

## Build a development preview

From a trusted source checkout on Apple silicon, run `scripts/terminal/preview.sh`. This requires Rust and Cargo, the locked dependencies already cached, and Apple's command line tools including Git and Python 3.9+. The script runs the installer tests, builds offline and checks the archive in a temporary home with scripted local replies. It leaves your installed CLI alone.

This is an unoptimized development build for local testing. Developer ID and notarization are outside this workflow. The CLI uses Rustls and disables self-update. The build omits the optional Code Mode runtime, embedded local inference, AWS providers, telemetry and OpenTelemetry. The native `permagent code` command and connections to a separate Ollama server are available. See `BUILD.txt` for the exact flags and checksums. A modified checkout can contain changes beyond the listed revision.

From the checkout root, verify and try your build in a fresh extraction directory.

```sh
cd target/terminal-dev &&
  shasum -a 256 -c permagent-dev-macos-arm64.zip.sha256 &&
  preview=$(mktemp -d) &&
  unzip permagent-dev-macos-arm64.zip -d "$preview" &&
  cd "$preview/permagent-dev-macos-arm64" &&
  shasum -a 256 -c SHA256SUMS &&
  codesign --verify --strict ./permagent &&
  ./permagent code --dry-run "Fix the failing pagination test"
```

Use `./permagent` directly or install with `./install.sh --bin-dir "$HOME/.local/permagent-dev/bin"` to keep the preview separate from an existing managed installation.

## Try a small repair without a model

From the extracted folder on macOS, with Apple Command Line Tools installed, try a standalone Python module with trusted `unittest.TestCase` tests that import it by name.

```sh
./permagent repair /path/to/pagination.py /path/to/test_pagination.py
```

The command prints a unified diff to stdout and a summary to stderr. It never applies the change. After installation you can run `permagent repair` anywhere. No checkout registration, model key, network connection or saved profile is needed.

The search ranks lines by how often passing and failing tests run them. It tries up to 12 small edits to operators, boundaries, iteration direction and argument order. Set `--limit` from 1 to 48. A proposed edit must pass the entire suite twice in fresh sandboxed Python processes. Exit 0 means the original tests passed or a verified proposal was printed. Exit 1 means no verified edit or an incomplete run. Invalid arguments exit 2.

Review the diff and run independent tests before using it. Passing the same tests used to search can conceal overfitting. Use small UTF-8 modules with simple file names, direct test methods and standard-library imports. Additional project files, network access, third-party packages and skipped tests are unsupported. A failed import, a resource limit or incompatible test discovery can prevent a check from completing. The subject and tests share an interpreter inside the macOS sandbox. Use a disposable environment for untrusted code.

### Optional local model fallback

To allow one additional single-line edit, start a trusted local Ollama server and choose the exact `name:tag` of a downloaded model from `ollama list`. Cloud tags are unsupported.

```sh
permagent repair --local-model qwen2.5-coder:7b --limit 12 pagination.py test_pagination.py
```

The offline search runs first. Passing tests, an incomplete baseline or a verified offline edit end the search without a model call. If the baseline completed with failures and the offline search found no verified edit, Permagent can send the source to local Ollama using an isolated profile. Test files stay out of the model request. Check the source for secrets first. A syntax check rejects model edits that change function parameters or introduce an obvious path to an implicit `None` return. It cannot guarantee correctness. The edit must pass the suite twice before you see a diff. Your files stay unchanged.

## Install and connect a model

```sh
./install.sh
export PATH="$HOME/.local/bin:$PATH"
command -v permagent
permagent --version
permagent configure
```

The installer checks all packaged files and installs the executable and its ownership receipt in `~/.local/bin`. The export above lasts for this shell. To make it persistent, add it to your shell startup file. Use `./install.sh --bin-dir "$HOME/bin"` to choose a different directory. If the desktop app already manages your command, keep its launcher and run this copy by absolute path.

In the setup menu, select **Choose a provider** for a local server or an existing account. With an existing configuration, select **Configure Providers**. Choose a model with tool support. Hosted providers can receive code and prompts and charge for configuration checks and subsequent work. Permagent can reuse existing local settings. Check saved routes before starting a sensitive task.

## Start with a small change

Open a trusted Git checkout with at least one commit. Start with a clean working tree so you can identify changes.

```sh
git status --short
permagent packs show
permagent code "Find a missing edge case in pagination, add a regression test and run it."
```

The first real launch registers the checkout locally if needed. Run `permagent code` without a task for a conversation. Interactive mode requests tool approvals. Inspect the test output, any review decisions and the Git diff before accepting work. This is an agent with access to your development environment. Use a disposable checkout to evaluate unfamiliar tools.

### Control routing

Try a comparison without connecting any of these providers. This example reads the built-in model data and leaves assignments unchanged.

```sh
permagent packs recommend --models anthropic/claude-haiku-4-5-20251001,openai/gpt-5.4-mini,custom_deepseek/deepseek-chat
```

- `permagent code --provider ollama --model qwen3` selects a session model if you have that model available. Delegated work may use other configured models.
- `permagent packs recommend` ranks available candidates by role. `permagent packs apply --dry-run` previews changes. Both may probe your local Ollama server.
- A local Ollama server can also proxy a hosted model. Cloud tags such as `:cloud` and `:480b-cloud` are excluded from free local recommendations. If Ollama reports a remote alias during a local request, Permagent stops before sending the prompt. Missing or stale server metadata can hide an alias. Use a trusted server and a downloaded model for private work.
- `permagent packs apply` fills eligible unassigned roles. Review saved assignments with `permagent packs show --json`. Use `permagent packs set --help` to pin one role.
- Review per-turn cost estimates and your provider's usage records. A recommendation or estimate does not enforce a spending limit.

### Preview a single Python edit locally (experimental)

Use this helper for a draft you can review and test. On the 34 Python exercises from Aider Polyglot, neither one-turn prompt solved a full exercise with the bundled recipe and local 7B model. Compact used 55.9% fewer total tokens. A separate retry with test feedback on each compact answer produced no complete solves and erased those savings. The regular coding harness and configured model router were outside the comparison.

If Ollama is running locally with `qwen2.5-coder:7b` already downloaded, you can inspect a proposed change before touching your checkout. From the extracted folder run

```sh
python3 -IB propose.py --binary ./permagent /path/to/pagination.py "Handle a partial last page"
```

The helper sends the named file and your request to the local model. It shows a unified diff on stdout and the recorded input and output tokens on stderr. It does not modify the original file, execute the proposal or run tests. Review the change and verify it in your project. Paths in the diff show only the file name. Use `--full` to compare the standard system prompt with the compact default.

Each request starts a fresh CLI profile with one model turn. CLI writes are restricted to a temporary folder and network access to the local Ollama port. Use a trusted local server. Avoid secrets. The helper accepts regular UTF-8 Python files with simple names. It rejects template delimiters and prompts above 32,000 bytes. Other tasks can use `permagent code`.

### Inspect token use

From the extracted directory, run `python3 -B usage.py --days 30`. Add `--by-model` to see which providers and models handled the calls. Add `--json` for automation. The report opens the local ledger read-only. It reads usage counts, timing classifications and recipe titles. It skips conversations, account credentials and provider calls.

Cache reads count toward total input. The percentage shows the share of input served from cache. Compare the dollars spent on writes and reads separately. The first call often creates the most expensive prefix. A stable prefix does not guarantee a provider hit. Each call appears once. Goal-linked calls take priority and can include non-coding goals. The coding group includes remaining calls from the built-in recipe and its child sessions. Costs reflect recorded estimates, which may differ from your bill.

### Automation

`permagent code --auto "Run the project tests and fix the pagination failure"` explicitly approves tool calls, including edits and shell commands. Use an isolated trusted workspace and set provider spending limits first. Piping input into interactive mode never grants approval.

| Exit | Meaning |
| --- | --- |
| 0 | The run finished successfully. Check its report for changes. |
| 1 | Setup or execution failed. |
| 2 | Invalid command arguments. |
| 3 | Review or an open coordinator decision needs a person. Inspect the reported ID and question before continuing. |
| 4 | Provider refused authentication or billing and no fallback was available. |

## Upgrade or remove

Verify a newer archive, extract it in a separate directory and run its `./install.sh` with the same destination. Standalone installs use manual upgrades. Run `./install.sh --uninstall` from an extracted archive to remove the managed executable and receipt. Repeat any custom `--bin-dir`. Configuration, sessions, credentials and project files remain on disk.

[Source and issue tracker](https://github.com/make-tuned-unit/permagent-runtime) · Derived from Goose · Apache 2.0 · See LICENSE
