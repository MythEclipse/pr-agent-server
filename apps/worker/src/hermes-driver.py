#!/usr/bin/env python3
"""Run one Hermes Agent turn in-process, for the PR-queue worker.

WHY A DRIVER RATHER THAN THE `hermes` CLI
-----------------------------------------
Every headless entry point the CLI offers (`-z`, `chat -q`, `chat --oneshot`,
`chat --query-file`) routes the turn through a **gateway daemon**
(`hermes_cli.gateway_chat_startup.launch_gateway_chat`, and
`cli_agent_setup_mixin._init_agent` builds a `GatewayAgent`). A host that already
runs Hermes as a service refuses to start a second gateway — "One gateway per
host serves every profile" — and a private `HERMES_HOME` cannot reserve the
profiles the live gateway owns. Probed on 2026-12-13: every CLI variant failed
with `Gateway could not start`, while importing `AIAgent` directly ran the turn
with no gateway at all.

So this driver imports the agent and drives it, which is also what gives the
worker a machine-readable result instead of scraping a banner. `run_conversation`
returns a dict carrying `completed` / `failed` / `partial` / `interrupted` /
`error` / `failure_reason` / `turn_exit_reason` / `api_calls`, and
`turn_exit_reason == "max_iterations_reached(N/N)"` is how a capped turn is
recognised. The CLI exits 0 in that case and in the auth-failure case, so its
exit code cannot carry this contract.

THE CONTRACT WITH THE CALLER (`hermes-agent.ts`)
------------------------------------------------
argv:  driver.py <spec.json>
spec:  {workdir, prompt, maxTurns, model, baseUrl, resultFile, toolsets}
env:   PR_AGENT_HERMES_API_KEY (never argv, never the spec file)
out:   the JSON result at `resultFile`, always, even on failure.

Exit status is 0 whenever the driver could write its result — the caller reads
the result, not the status. A non-zero exit means the driver itself broke
(import error, unreadable spec), and the caller reports that as `[INFRA]`.

ISOLATION IS LOAD-BEARING. Without `skip_context_files` / `skip_memory` /
`load_soul_identity=False` the turn loads the operator's SOUL.md rules, memory
and skills, and a coding instruction competes with a standing-rules prompt. The
probe that first ran with the defaults edited the wrong files and committed
twice on its own. These four flags keep the turn a bare coding agent.
"""
from __future__ import annotations

import json
import os
import sys
import traceback


def _write(path: str, payload: dict) -> None:
    tmp = f"{path}.tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(payload, fh)
    os.replace(tmp, path)


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: hermes_driver.py <spec.json>", file=sys.stderr)
        return 2

    spec_path = sys.argv[1]
    try:
        with open(spec_path, encoding="utf-8") as fh:
            spec = json.load(fh)
    except (OSError, ValueError) as exc:
        print(f"hermes_driver: cannot read spec: {exc}", file=sys.stderr)
        return 2

    result_file = spec["resultFile"]
    workdir = spec["workdir"]

    api_key = os.environ.pop("PR_AGENT_HERMES_API_KEY", "")
    if not api_key:
        _write(result_file, {"ok": False, "error": "no PR_AGENT_HERMES_API_KEY in the environment"})
        return 0

    install_root = spec["installRoot"]
    sys.path.insert(0, install_root)

    # TERMINAL_CWD is the anchor every relative path resolves against — the file
    # tools' base dir AND the terminal tool's start dir. `AIAgent(cwd=...)` alone
    # only records the session's cwd for context files; a probe with only that
    # set had the agent write `math.js` into $HOME and report `pwd` as $HOME.
    os.environ["TERMINAL_CWD"] = workdir
    os.chdir(workdir)

    try:
        from run_agent import AIAgent
    except Exception as exc:  # noqa: BLE001 - any import failure is a deploy fault
        _write(
            result_file,
            {"ok": False, "error": f"cannot import AIAgent from {install_root}: {exc}"},
        )
        return 0

    try:
        agent = AIAgent(
            base_url=spec["baseUrl"],
            api_key=api_key,
            model=spec["model"],
            max_iterations=int(spec["maxTurns"]),
            enabled_toolsets=list(spec["toolsets"]),
            cwd=workdir,
            # See the module docstring: these four keep the operator's identity
            # out of the turn.
            skip_context_files=True,
            skip_memory=True,
            load_soul_identity=False,
            skip_background_review=True,
            # No TTY and nobody to answer a prompt: silence the console surface
            # rather than let a progress line corrupt the result stream.
            quiet_mode=True,
            tool_progress_mode="off",
            verbose_logging=False,
        )
        result = agent.run_conversation(spec["prompt"], system_message=spec.get("systemMessage"))
    except Exception as exc:  # noqa: BLE001 - a crashed turn is a failed run, not a crash
        _write(
            result_file,
            {
                "ok": False,
                "error": f"{type(exc).__name__}: {exc}",
                "traceback": traceback.format_exc()[-2000:],
            },
        )
        return 0

    # Only the fields the worker reads. `messages` is the whole transcript and
    # would be megabytes of noise in the report.
    _write(
        result_file,
        {
            "ok": True,
            "completed": bool(result.get("completed")),
            "failed": bool(result.get("failed")),
            "partial": bool(result.get("partial")),
            "interrupted": bool(result.get("interrupted")),
            "apiCalls": result.get("api_calls"),
            "error": result.get("error"),
            "failureReason": result.get("failure_reason"),
            "failureRetryable": result.get("failure_retryable"),
            "turnExitReason": result.get("turn_exit_reason"),
            "finalResponse": result.get("final_response") or "",
        },
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
