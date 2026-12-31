#!/usr/bin/env python3
"""Run a cargo test command with a stall watchdog and emit ::error:: summaries.

Parallel libtest buffers per-test lines until completion, so a deadlocked test
leaves no trace in normal output. On stall or timeout we kill the child tree and
re-run serially (--test-threads=1), where libtest prints `test <name> ... ` before
executing the test, exposing the exact test that hangs in annotations.
"""

import argparse
import os
import re
import signal
import subprocess
import sys
import threading
import time
from collections import Counter

ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")


def strip_ansi(text: str) -> str:
    return ANSI_RE.sub("", text)


def emit_error(title: str, body: str) -> None:
    body = strip_ansi(body)[:1400]
    body = "".join(c for c in body if c == "\n" or (c.isprintable() and c not in "\r\t"))
    esc = body.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")[:1800]
    safe_title = title.replace("%", "%25").replace(":", "-").replace("\n", " ")
    print(f"::error title={safe_title}::{esc}", flush=True)


def kill_tree(proc: subprocess.Popen) -> None:
    try:
        if os.name == "nt":
            subprocess.run(
                ["taskkill", "/F", "/T", "/PID", str(proc.pid)],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=15,
                check=False,
            )
        else:
            os.killpg(proc.pid, signal.SIGKILL)
    except Exception:
        pass
    try:
        proc.kill()
    except Exception:
        pass


def run_attempt(cmd, log_path, stall_limit, max_total):
    with open(log_path, "wb", buffering=0) as log_file:
        kwargs = {
            "stdout": subprocess.PIPE,
            "stderr": subprocess.STDOUT,
            "bufsize": 0,
        }
        if os.name == "nt":
            kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP
        else:
            kwargs["start_new_session"] = True
        proc = subprocess.Popen(cmd, **kwargs)
        last_activity = [time.monotonic()]
        stopped_reading = []

        def reader():
            try:
                while True:
                    chunk = proc.stdout.read(4096)
                    if not chunk:
                        break
                    last_activity[0] = time.monotonic()
                    try:
                        log_file.write(chunk)
                    except Exception:
                        pass
                    try:
                        sys.stdout.buffer.write(chunk)
                        sys.stdout.buffer.flush()
                    except Exception:
                        pass
            finally:
                stopped_reading.append(True)

        t = threading.Thread(target=reader, daemon=True)
        t.start()
        started = time.monotonic()
        reason = None
        while proc.poll() is None:
            now = time.monotonic()
            if now - last_activity[0] > stall_limit:
                reason = f"no test output for {int(now - last_activity[0])}s (limit {stall_limit}s)"
                break
            if now - started > max_total:
                reason = f"total runtime exceeded {max_total}s"
                break
            time.sleep(1.0)
        if reason is not None:
            print(f"\n[ci_test_guard] stall watchdog triggered: {reason}", flush=True)
            kill_tree(proc)
            t.join(timeout=10)
            return None, reason, started
        t.join(timeout=15)
        return proc.returncode, None, started


def add_test_args(cmd, serial):
    if not serial:
        return list(cmd)
    out = list(cmd)
    if "--" in out:
        idx = out.index("--")
        out.insert(idx + 1, "--test-threads=1")
    else:
        out += ["--", "--test-threads=1"]
    return out


def summarize(log_paths, stall_notes):
    failures_by_bin = []
    failed_names = []
    detail_by_name = {}
    fallback_panic = ""
    for path in log_paths:
        if not os.path.exists(path):
            continue
        text = strip_ansi(open(path, "r", encoding="utf-8", errors="replace").read())
        target = ""
        for line in text.splitlines():
            s = line.strip()
            if s.startswith("Running ") or s.startswith("Doc-tests "):
                target = s
            if s.startswith("test result: FAILED"):
                failures_by_bin.append(f"{target} => {s}")
        names_here = re.findall(r"^---- (\S+) stdout ----", text, re.M)
        names_here += re.findall(r"^test (\S+) \.\.\. FAILED\b", text, re.M)
        last_failures = text.rfind("\nfailures:\n")
        if last_failures != -1:
            tail = text[last_failures:].split("\ntest result:")[0]
            names_here += re.findall(r"^ {4}(\S+)\s*$", tail, re.M)
        for name in names_here:
            if name not in failed_names:
                failed_names.append(name)
        if not fallback_panic:
            pi = text.rfind("panicked at")
            if pi != -1:
                fallback_panic = text[max(0, pi - 120):pi + 900]
        for name in failed_names:
            if name in detail_by_name:
                continue
            marker = f"---- {name} stdout ----"
            idx = text.find(marker)
            if idx != -1:
                chunk = text[idx + len(marker):]
                end_idx = chunk.find("\n---- ")
                if end_idx != -1:
                    chunk = chunk[:end_idx]
                cut = chunk.find("\nfailures:\n")
                if cut != -1:
                    chunk = chunk[:cut]
                lines = [ln.strip() for ln in chunk.splitlines() if ln.strip()]
                start = 0
                for i, ln in enumerate(lines):
                    if "panicked at" in ln:
                        start = i
                        break
                detail_by_name[name] = "\n".join(lines[start:start + 10])[:900]
    if failures_by_bin:
        emit_error("failed test binaries", "\n".join(failures_by_bin[:15]))
    if failed_names:
        emit_error("failed test names", "\n".join(failed_names[:20]))
    for name in failed_names[:5]:
        body = detail_by_name.get(name) or fallback_panic
        if body:
            emit_error(f"failure: {name}", body)
    for note in stall_notes:
        emit_error("test watchdog stall", note)
    if not failures_by_bin and not failed_names and not stall_notes:
        for path in log_paths:
            if os.path.exists(path):
                emit_error("test command failed without test summary", tail_log(path, 30))
                break


def progress_tail(path, prefix="[agent_403]", max_lines=12):
    if not os.path.exists(path):
        return ""
    out = []
    for ln in strip_ansi(open(path, "r", encoding="utf-8", errors="replace").read()).splitlines():
        s = ln.strip()
        if prefix in s and "heartbeat" not in s:
            pos = s.find(prefix)
            out.append(s[pos:])
    return "\n".join(out[-max_lines:])


def tail_log(path, max_lines=30):
    if not os.path.exists(path):
        return "<no log file>"
    lines = [
        ln for ln in strip_ansi(open(path, "r", encoding="utf-8", errors="replace").read()).splitlines()
        if ln.strip()
    ]
    return "\n".join(lines[-max_lines:])


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--log", default="test.log")
    parser.add_argument("--stall", type=int, default=150)
    parser.add_argument("--max-total", type=int, default=1200)
    parser.add_argument("--retry-serial-stall", type=int, default=90)
    parser.add_argument("--retry-serial-max", type=int, default=600)
    parser.add_argument("--serial-only", action="store_true")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    cmd = args.command
    if cmd and cmd[0] == "--":
        cmd = cmd[1:]
    if not cmd:
        parser.error("missing cargo command after --")

    serial_first = args.serial_only
    first_cmd = add_test_args(cmd, serial_first)
    rc, stall, started = run_attempt(first_cmd, args.log, args.stall, args.max_total)
    stall_notes = []
    logs = [args.log]

    if stall is not None:
        info = (
            f"Command {first_cmd!r} stalled ({stall}).\n"
            f"Last progress checkpoints:\n{progress_tail(args.log)}\n"
            f"Last log lines from {args.log}:\n{tail_log(args.log, 12)}"
        )
        if serial_first:
            stall_notes.append(info + "\n\nSerial run: last `test <name> ...` line without trailing result is the hung test.")
            summarize(logs, stall_notes)
            return 124
        print("[ci_test_guard] re-running serially to identify the stalled test...", flush=True)
        serial_log = args.log + ".serial"
        serial_cmd = add_test_args(cmd, True)
        src_rc, serial_stall, _ = run_attempt(
            serial_cmd, serial_log, args.retry_serial_stall, args.retry_serial_max
        )
        logs.append(serial_log)
        if serial_stall is not None:
            stall_notes.append(
                info
                + f"\n\nSerial re-run ALSO stalled ({serial_stall}). The last incomplete line below (`test ... ` without result) is the hanging test:\n"
                + tail_log(serial_log, 35)
            )
        else:
            stall_notes.append(
                info
                + f"\n\nSerial re-run finished with exit code {src_rc} (hang likely occurs under parallel test execution). "
                + f"Serial log tail:\n{tail_log(serial_log, 20)}"
            )
        summarize(logs, stall_notes)
        return 124

    if rc != 0:
        summarize(logs, [])
    return rc if rc is not None else 1


if __name__ == "__main__":
    sys.exit(main())
