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
spec:  {workdir, prompt, maxTurns, model, baseUrl, resultFile, eventsFile,
        toolsets, disabledToolsets, skipContextFiles, skipMemory,
        loadSoulIdentity, skipBackgroundReview}
env:   PR_AGENT_HERMES_API_KEY (never argv, never the spec file)
out:   the JSON result at `resultFile`, always, even on failure.
live:  append-only JSONL at `eventsFile` (tool/assistant/progress/final) so the
       worker can tail the run into the /agent dashboard while it is active.

Exit status is 0 whenever the driver could write its result — the caller reads
the result, not the status. A non-zero exit means the driver itself broke
(import error, unreadable spec), and the caller reports that as `[INFRA]`.

By default the driver enables the full Hermes toolset (`["all"]`) with only
interactive `clarify` disabled, and loads context files, memory, SOUL identity,
and background review. Callers that need a bare coding turn can opt into
isolation via `skipContextFiles`, `skipMemory`, `loadSoulIdentity=False`, and
`skipBackgroundReview=True` (set by `PR_AGENT_HERMES_ISOLATED=1`).
"""
from __future__ import annotations

import json
import os
import re
import sys
import threading
import time
import traceback

_CRED_RE = re.compile(r"(?i)(https?://)[^/@\s]+@")
_MAX_ASSISTANT_EVENTS = 24


def _redact(text: object) -> str:
    return _CRED_RE.sub(r"\1[REDACTED]@", str(text))


def _write(path: str, payload: dict) -> None:
    tmp = f"{path}.tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(payload, fh)
    os.replace(tmp, path)


class EventLog:
    """Append-only JSONL sink for the live /agent trace. Never raises."""

    def __init__(self, path: str | None) -> None:
        self._path = path
        self._lock = threading.Lock()
        self._state_lock = threading.Lock()
        self._seq = 0
        self._turn = 0
        self._tool_calls = 0
        self._tools: dict[str, dict] = {}
        self._pending_by_tool: dict[str, list[dict]] = {}
        self._assistant_events = 0
        self._agent: object | None = None

    def attach(self, agent: object) -> None:
        with self._state_lock:
            self._agent = agent

    def _counters(self) -> dict[str, object]:
        agent = self._agent
        prompt = _int_attr(agent, "session_prompt_tokens")
        completion = _int_attr(agent, "session_completion_tokens")
        total = _int_attr(agent, "session_total_tokens") or (prompt + completion)
        turns = _int_attr(agent, "session_api_calls") or self._turn
        served = getattr(agent, "last_served_model", None) or getattr(agent, "model", None)
        return {
            "turns_used": turns,
            "tool_calls_count": self._tool_calls,
            "prompt_tokens": prompt,
            "completion_tokens": completion,
            "total_tokens": total,
            "served_model": str(served) if served else None,
        }

    def emit(self, event_type: str, **fields: object) -> None:
        if not self._path:
            return
        with self._state_lock:
            turn = self._turn
        with self._lock:
            self._seq += 1
            payload = {"t": int(time.time() * 1000), "seq": self._seq, "turn": turn, "type": event_type}
            for key, value in fields.items():
                if key in ("command", "content", "error", "final_response") and isinstance(value, str):
                    value = _redact(value)
                payload[key] = value
            line = json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
            try:
                with open(self._path, "a", encoding="utf-8") as fh:
                    fh.write(line + "\n")
            except OSError:
                pass

    def on_step(self, api_call_count: object, *_args: object, **_kwargs: object) -> None:
        try:
            with self._state_lock:
                self._turn = int(api_call_count or 0)
                counters = self._counters()
            self.emit("progress", **counters)
        except Exception:  # noqa: BLE001
            pass

    def on_tool_progress(self, event_type: object, tool_name: object = None, preview: object = None,
                         display_args: object = None, **kwargs: object) -> None:
        try:
            call_id = str(kwargs.get("tool_call_id") or "")
            if event_type == "tool.started":
                command = _tool_command(tool_name, display_args, preview)
                tool_key = str(tool_name or "")
                with self._state_lock:
                    turn = self._turn
                    entry = {"command": command, "turn": turn}
                    if call_id:
                        self._tools[call_id] = entry
                    else:
                        self._pending_by_tool.setdefault(tool_key, []).append(entry)
                    self._tool_calls += 1
                self.emit(
                    "tool",
                    phase="start",
                    tool_call_id=call_id or None,
                    tool_name=tool_key,
                    command=command,
                    turn=turn,
                )
            elif event_type == "tool.completed":
                raw = kwargs.get("result")
                text, exit_code, timed_out = _tool_result(raw, kwargs.get("is_error"))
                duration = kwargs.get("duration")
                tool_key = str(tool_name or "")
                with self._state_lock:
                    if call_id and call_id in self._tools:
                        known = self._tools.pop(call_id, {})
                    else:
                        pending = self._pending_by_tool.get(tool_key)
                        known = pending.pop(0) if pending else {}
                    turn = known.get("turn", self._turn)
                self.emit(
                    "tool",
                    phase="result",
                    tool_call_id=call_id or None,
                    tool_name=tool_key,
                    command=known.get("command"),
                    turn=turn,
                    content=text,
                    exit_code=exit_code,
                    timed_out=timed_out,
                    truncated_bytes=0,
                    duration_ms=int(float(duration) * 1000) if isinstance(duration, (int, float)) else None,
                )
        except Exception:  # noqa: BLE001 - a broken trace must never break the turn
            pass

    def on_interim(self, text: object, *_args: object, **_kwargs: object) -> None:
        try:
            if not isinstance(text, str) or not text.strip():
                return
            with self._state_lock:
                if self._assistant_events >= _MAX_ASSISTANT_EVENTS:
                    return
                self._assistant_events += 1
                turn = self._turn
            self.emit("assistant", content=text, prompt_tokens=None, completion_tokens=None, turn=turn)
        except Exception:  # noqa: BLE001
            pass


def _tool_command(tool_name: object, display_args: object, preview: object) -> str | None:
    if isinstance(display_args, dict):
        for key in ("command", "code", "path", "query", "pattern", "url", "prompt", "name"):
            value = display_args.get(key)
            if isinstance(value, str) and value.strip():
                return value
    if isinstance(preview, str) and preview.strip():
        return preview
    return None


def _tool_result(raw: object, is_error: object) -> tuple[str, int | None, bool]:
    text = raw if isinstance(raw, str) else ("" if raw is None else str(raw))
    exit_code: int | None = None
    timed_out = False
    try:
        parsed = json.loads(text)
    except (TypeError, ValueError):
        parsed = None
    if isinstance(parsed, dict):
        code = parsed.get("exit_code")
        if isinstance(code, int) and not isinstance(code, bool):
            exit_code = code
            timed_out = code == 124
        output = parsed.get("output")
        error = parsed.get("error")
        if isinstance(output, str):
            text = output
        elif isinstance(error, str) and error:
            text = error
        if isinstance(error, str) and error and isinstance(output, str) and output:
            text = f"{output}\n{error}"
    if exit_code is None and isinstance(is_error, bool) and is_error:
        exit_code = 1
    return text, exit_code, timed_out


def _int_attr(obj: object, name: str) -> int:
    try:
        value = getattr(obj, name, 0)
    except Exception:  # noqa: BLE001
        return 0
    return value if isinstance(value, int) and not isinstance(value, bool) else 0


def _int_field(payload: dict, key: str, fallback: int) -> int:
    value = payload.get(key)
    return value if isinstance(value, int) and not isinstance(value, bool) else fallback


def _emit_failure(events: EventLog, model: object, error: str) -> None:
    with events._state_lock:
        counters = events._counters()
    if not counters.get("served_model") and model:
        counters["served_model"] = str(model)
    events.emit("progress", **counters)
    events.emit(
        "final",
        ok=False,
        completed=False,
        final_response="",
        error=error,
        turn_exit_reason=None,
        apiCalls=counters.get("turns_used", 0),
    )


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
    events = EventLog(spec.get("eventsFile"))

    api_key = os.environ.pop("PR_AGENT_HERMES_API_KEY", "")
    if not api_key:
        message = "no PR_AGENT_HERMES_API_KEY in the environment"
        _emit_failure(events, spec.get("model"), message)
        _write(result_file, {"ok": False, "error": message})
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
        message = f"cannot import AIAgent from {install_root}: {exc}"
        _emit_failure(events, spec.get("model"), message)
        _write(
            result_file,
            {"ok": False, "error": message},
        )
        return 0

    try:
        enabled_toolsets = list(spec.get("toolsets") or ["all"])
        disabled_toolsets = list(spec.get("disabledToolsets") if "disabledToolsets" in spec else ["clarify"])
        agent_kwargs = dict(
            base_url=spec["baseUrl"],
            api_key=api_key,
            model=spec["model"],
            enabled_toolsets=enabled_toolsets,
            disabled_toolsets=disabled_toolsets or None,
            cwd=workdir,
            skip_context_files=bool(spec.get("skipContextFiles", False)),
            skip_memory=bool(spec.get("skipMemory", False)),
            load_soul_identity=bool(spec.get("loadSoulIdentity", True)),
            skip_background_review=bool(spec.get("skipBackgroundReview", False)),
            # No TTY and nobody to answer a prompt: silence the console surface
            # rather than let a progress line corrupt the result stream.
            quiet_mode=True,
            tool_progress_mode="off",
            verbose_logging=False,
            # Live trace only: the callbacks fire regardless of the console gating above.
            tool_progress_callback=events.on_tool_progress,
            step_callback=events.on_step,
            interim_assistant_callback=events.on_interim,
        )
        raw_max_turns = spec.get("maxTurns")
        if isinstance(raw_max_turns, int) and not isinstance(raw_max_turns, bool) and raw_max_turns > 0:
            agent_kwargs["max_iterations"] = raw_max_turns
        agent = AIAgent(**agent_kwargs)
        events.attach(agent)
        result = agent.run_conversation(spec["prompt"], system_message=spec.get("systemMessage"))
    except Exception as exc:  # noqa: BLE001 - a crashed turn is a failed run, not a crash
        message = f"{type(exc).__name__}: {exc}"
        _emit_failure(events, spec.get("model"), message)
        _write(
            result_file,
            {
                "ok": False,
                "error": message,
                "traceback": traceback.format_exc()[-2000:],
            },
        )
        return 0

    final_response = result.get("final_response") or ""
    error = result.get("error")
    api_calls = result.get("api_calls")
    with events._state_lock:
        fallback_turns = events._turn
        tool_calls_count = events._tool_calls
    events.emit(
        "progress",
        turns_used=_int_field(result, "api_calls", fallback_turns),
        tool_calls_count=tool_calls_count,
        prompt_tokens=_int_field(result, "prompt_tokens", _int_attr(agent, "session_prompt_tokens")),
        completion_tokens=_int_field(result, "completion_tokens", _int_attr(agent, "session_completion_tokens")),
        total_tokens=_int_field(result, "total_tokens", _int_attr(agent, "session_total_tokens")),
        served_model=result.get("served_model") or getattr(agent, "last_served_model", None) or spec.get("model"),
    )
    events.emit(
        "final",
        ok=True,
        completed=bool(result.get("completed")),
        final_response=final_response,
        error=error,
        turn_exit_reason=result.get("turn_exit_reason"),
        apiCalls=api_calls,
    )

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
            "apiCalls": api_calls,
            "error": error,
            "failureReason": result.get("failure_reason"),
            "failureRetryable": result.get("failure_retryable"),
            "turnExitReason": result.get("turn_exit_reason"),
            "finalResponse": final_response,
        },
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
