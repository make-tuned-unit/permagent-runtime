"""Paired development statistics for the frozen Python Polyglot protocol."""
import math
import random

N = 34
SEED = 20261214
DRAWS = 10_000
METRICS = ("input_tokens", "output_tokens", "api_usd", "seconds")


def _match(rows):
    profiles = {"full": {}, "compact": {}}
    for row in rows:
        if not isinstance(row, dict) or not {"task", "profile", "passed", *METRICS} <= row.keys():
            raise ValueError("Expected a complete attempt row, using None for unknown usage")
        task, profile = row["task"], row["profile"]
        if (not isinstance(task, str) or not task or task != task.strip()
                or profile not in ("full", "compact") or type(row["passed"]) is not bool):
            raise ValueError("Invalid task, profile or pass flag")
        if task in profiles[profile]:
            raise ValueError(f"Duplicate attempt for {task} in {profile}")
        for key in METRICS:
            value = row[key]
            if value is not None:
                valid = type(value) is int if key.endswith("_tokens") else type(value) in (int, float)
                if not valid or value < 0 or not math.isfinite(value):
                    raise ValueError(f"Invalid {key} for {task}")
        profiles[profile][task] = row
    full, compact = profiles.values()
    if len(full) != N or full.keys() != compact.keys():
        raise ValueError("Expected exactly 34 matched task pairs")
    return [(full[t], compact[t]) for t in sorted(full)]


def _totals(pairs, first, fallback=False):
    calls = []
    solved = 0
    for pair in pairs:
        row = pair[first]
        calls.append(row)
        if fallback and not row["passed"]:
            row = pair[1 - first]
            calls.append(row)
        solved += row["passed"]
    result = dict(tasks=N, calls=len(calls), solved=solved, rate=solved / N)
    for key in METRICS:
        values = [row[key] for row in calls]
        add = sum if key.endswith("_tokens") else math.fsum
        result[key] = None if None in values else add(values)
    a, b = result["input_tokens"], result["output_tokens"]
    tokens = None if a is None or b is None else a + b
    result["tokens"] = tokens
    result["tokens_per_solve"] = tokens / solved if tokens is not None and solved else None
    return result


def _paired(pairs, full, compact):
    both = sum(a["passed"] and b["passed"] for a, b in pairs)
    x, y = full["solved"] - both, compact["solved"] - both
    discordant = x + y
    tail = sum(math.comb(discordant, k) for k in range(min(x, y) + 1))
    probability = min(1.0, 2 * tail / 2**discordant)

    # Resample the same tasks for both profiles. Compute ratios of totals, so
    # failed calls still contribute tokens. Never discard zero-solve draws.
    complete = full["tokens"] is not None and compact["tokens"] is not None
    sample = [(a["passed"], b["passed"],
               a["input_tokens"] + a["output_tokens"] if complete else 0,
               b["input_tokens"] + b["output_tokens"] if complete else 0)
              for a, b in pairs]
    rng = random.Random(SEED)
    rates, ratios = [], []
    for _ in range(DRAWS):
        sa, sb, ta, tb = map(sum, zip(*rng.choices(sample, k=N)))
        rates.append((sb - sa) / N)
        if complete and sa and sb:
            ratios.append(tb / sb - ta / sa)

    def interval(draws):
        if len(draws) != DRAWS:
            return None
        draws.sort()
        return [draws[249], draws[9749]]  # nearest-rank 2.5% and 97.5%

    a, b = full["tokens_per_solve"], compact["tokens_per_solve"]
    return dict(
        both_solved=both, neither_solved=N - both - discordant, full_only_solved=x,
        compact_only_solved=y, mcnemar_exact_two_sided_p=probability,
        compact_minus_full_rate=(y - x) / N, paired_bootstrap_95_rate=interval(rates),
        compact_minus_full_tokens_per_solve=None if a is None or b is None else b - a,
        paired_bootstrap_95_tokens_per_solve=interval(ratios),
        undefined_token_draws=DRAWS - len(ratios), draws=DRAWS, seed=SEED,
    )


def compare(rows):
    """Compare 34 matched pairs. All differences and intervals are compact minus full.

    The caller checks the task names against its pinned fixture index. Oracle
    orders simulate a trusted pass check, charging only the calls each uses.
    """
    pairs = _match(rows)
    full, compact = _totals(pairs, 0), _totals(pairs, 1)
    return dict(full=full, compact=compact, paired=_paired(pairs, full, compact),
                offline_oracle=dict(full_then_compact=_totals(pairs, 0, True),
                                    compact_then_full=_totals(pairs, 1, True)))
