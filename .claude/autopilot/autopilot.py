#!/usr/bin/env python3
"""eLibrary autopilot: keeps Claude Code working on this project across usage
limits and context resets (decisions D-105 to D-108, protocol in PROTOCOL.md).

Subcommands
  statusline        status-line command: records context and usage limits, prints a short line
  hook              hook command for PostToolUse, Stop and StopFailure
  tick              supervisor decision; run by the systemd user timer and by the Stop hook
  step-done [--wip] [--note TEXT]
                    called by Claude at the end of a step (autopilot session only)
  handover [--wip] [--note TEXT]
                    called by a manual session at 85% context (D-112): the supervisor closes
                    it once idle and starts a fresh autopilot session from STATUS.md
  attach [--follow] show the current session in this terminal; --follow re-attaches to each
                    new session (the VS Code task "Autopilot: follow sessions" runs this, D-109)
  pause [REASON] | resume | status | install | uninstall

Only the standard library and tools already on this machine are used
(python3, systemd, notify-send, git, claude, VS Code tasks).
"""
import argparse
import contextlib
import fcntl
import json
import os
import re
import select
import signal
import shutil
import subprocess
import sys
import time
from pathlib import Path

PROJECT = Path(__file__).resolve().parents[2]
STATE = Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local/state") / "elibrary-autopilot"
UNIT = "elibrary-autopilot"
AWAKE_UNIT = f"{UNIT}-awake.service"
CTX_LIMIT = 85  # D-130/D-131: the EARLIEST context at which a new session may start (a floor, not a cap)
WEEKLY_CAP = 99  # D-108: stop unattended work at 99 % of the weekly limit
FIVE_HOUR_CAP = 100
MAX_LAUNCHES_PER_HOUR = 4  # runaway guard
TICK_MINUTES = 15
ACTIVE_GRACE = 20 * 60  # D-128: stay awake this long after the last hook of any session
TOUCH_EVERY = 60  # at most one activity write per minute
STUCK_AFTER = 15 * 60  # D-129: a session idle this long without step-done is stuck
MAX_STUCK_PER_6H = 3  # D-129: then pause instead of looping
CMD_TIMEOUT = 60

NEW_PROMPT = (
    "Autopilot step. Read .claude/autopilot/PROTOCOL.md and follow it: read planning/STATUS.md, "
    "do the next step, then the following ones one after another (D-130); do the handoff and "
    "step-done only when the context is at 85% or more and the current step is finished (a step "
    "may run past 85%), or nothing unblocked is left (D-131)."
)
RESUME_PROMPT = (
    "Autopilot: this session was interrupted or went idle (usage limit, restart, ended turn). "
    "Continue the current step from where you stopped; when it is finished, take the next "
    "unblocked step of planning/STATUS.md in this same session. Follow "
    ".claude/autopilot/PROTOCOL.md: hand off only at 85% context or more, at a step boundary "
    "(D-131)."
)


# ---------- small helpers ----------

def now() -> float:
    return time.time()


def read_json(path: Path, default):
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        return default


def write_json(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(json.dumps(value, indent=1, sort_keys=True))
    os.replace(tmp, path)


@contextlib.contextmanager
def locked(name: str = ".lock"):
    """".lock" guards the state files (short holds); ".tick.lock" serialises supervisor ticks."""
    STATE.mkdir(parents=True, exist_ok=True)
    with open(STATE / name, "w") as fh:
        fcntl.flock(fh, fcntl.LOCK_EX)
        yield


def log(msg: str) -> None:
    STATE.mkdir(parents=True, exist_ok=True)
    with open(STATE / "log", "a") as fh:
        fh.write(time.strftime("%Y-%m-%d %H:%M:%S ") + msg + "\n")


def notify(msg: str) -> None:
    if shutil.which("notify-send"):
        subprocess.run(["notify-send", "-a", "eLibrary autopilot", "eLibrary autopilot", msg],
                       timeout=10, check=False, capture_output=True)


def run(cmd, **kw) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, timeout=CMD_TIMEOUT, check=False, capture_output=True, text=True, **kw)


def claude_bin() -> str:
    return shutil.which("claude") or str(Path.home() / ".local/bin/claude")


def session_path(sid: str) -> Path:
    return STATE / "sessions" / f"{sid}.json"


def update_session(sid: str, **fields) -> dict:
    with locked():
        s = read_json(session_path(sid), {})
        s.update(fields)
        write_json(session_path(sid), s)
        return s


def current() -> dict | None:
    return read_json(STATE / "current.json", None)


def set_current(value) -> None:
    write_json(STATE / "current.json", value)


def fmt_time(epoch) -> str:
    return time.strftime("%a %H:%M", time.localtime(epoch)) if epoch else "?"


# ---------- Claude session control (background sessions via the claude daemon) ----------

def agents() -> list[dict]:
    r = run([claude_bin(), "agents", "--json"])
    try:
        return json.loads(r.stdout) if r.returncode == 0 else []
    except ValueError:
        return []


def find_agent(sid: str, listing: list[dict]) -> dict | None:
    return next((a for a in listing if a.get("sessionId") == sid), None)


def is_real_session(a: dict) -> bool:
    """A running session with a conversation. Excludes stopped records (no pid, stale state) and the
    spare processes Claude keeps warm for the next start (listed unnamed, with no transcript)."""
    if not a.get("pid"):
        return False
    projects = Path.home() / ".claude" / "projects"
    return any(projects.glob(f"*/{a.get('sessionId')}.jsonl"))


def is_alive(a: dict | None) -> bool:
    """Listed with a live process (D-118: a crashed session's record keeps its last state)."""
    return bool(a) and pid_alive(a) and a.get("state") not in ("stopped", "exited")


def pid_alive(a: dict | None) -> bool:
    try:
        os.kill(int((a or {}).get("pid") or 0), 0)
        return bool((a or {}).get("pid"))
    except (OSError, ValueError):
        return False


def other_sessions_in_project(sid: str | None, listing: list[dict]) -> list[dict]:
    """Running sessions in this project other than `sid`. A record without a live process (a stopped
    or crashed session whose last state can be stale, D-118) and Claude's warm spares do not count."""
    root = str(PROJECT)
    return [a for a in listing
            if a.get("sessionId") != sid and is_real_session(a) and pid_alive(a)
            and (a.get("cwd") == root or str(a.get("cwd", "")).startswith(root + "/"))
            and a.get("state") not in ("done", "stopped", "exited")]


def is_busy(a: dict | None) -> bool:
    """Mid-turn: background sessions report `state`, sessions in a terminal report `status`."""
    return bool(a) and (a.get("state") == "working" or a.get("status") == "busy")


def stop_session(cur: dict) -> None:
    short = cur.get("short_id") or cur["session_id"][:8]
    run([claude_bin(), "stop", short])
    run([claude_bin(), "rm", short])
    log(f"stopped session {short}")


def transcript_tail(sid: str) -> tuple[bool, str]:
    """D-129: whether the owner ended the session with /exit after its last answer, and what the
    session last said (what it was stuck on)."""
    path = next(iter((Path.home() / ".claude" / "projects").glob(f"*/{sid}.jsonl")), None)
    if not path:
        return False, ""
    exited, said = False, ""
    for line in path.read_text(errors="replace").splitlines()[-300:]:
        try:
            row = json.loads(line)
        except ValueError:
            continue
        message = row.get("message") if isinstance(row.get("message"), dict) else {}
        content = message.get("content")
        if row.get("type") == "assistant" and isinstance(content, list):
            texts = [b.get("text", "") for b in content if b.get("type") == "text"]
            if texts:
                exited, said = False, " ".join(texts)[:700]
        elif row.get("type") == "user" and "<command-name>/exit" in str(content):
            exited = True
    return exited, said


def below_floor(s: dict) -> bool:
    """D-131: the session's last known context is below the 85 % floor, so its context is worth
    keeping and a stuck or ended session is resumed instead of replaced."""
    ctx = s.get("ctx")
    return ctx is not None and ctx < CTX_LIMIT


def note_stuck(sid: str, why: str) -> bool:
    """D-129: remember what a stuck session was doing for the next one; False after too many."""
    _, said = transcript_tail(sid)
    state = read_json(STATE / "stuck.json", {"events": []})
    events = [x for x in state.get("events", []) if now() - x < 6 * 3600] + [now()]
    write_json(STATE / "stuck.json", {"events": events, "note": f"{why} Its last words: {said}",
                                      "at": now()})
    return len(events) <= MAX_STUCK_PER_6H


def take_stuck_note() -> str:
    state = read_json(STATE / "stuck.json", {})
    note = state.pop("note", "") if now() - state.get("at", 0) < 7200 else ""
    write_json(STATE / "stuck.json", state)
    if not note:
        return ""
    return (" The previous session got stuck: " + note + " Do not repeat what blocked it. If something "
            "needs the owner, write the question in planning/04-architecture/open-decisions.md and "
            "continue with another unblocked step.")


def own_scope(n: int) -> list[str]:
    """D-122: under the timer's one-shot service, `claude --bg` may start the background daemon inside
    the service's control group, and systemd kills it when the tick ends (session 206001e1 died so).
    A transient user scope gives the daemon its own control group that outlives the tick."""
    if not os.environ.get("INVOCATION_ID") or not shutil.which("systemd-run"):
        return []
    return ["systemd-run", "--user", "--scope", "--quiet", "--collect",
            f"--unit=elibrary-claude-{n}-{int(now())}"]


def launch(resume_sid: str | None = None) -> None:
    state = read_json(STATE / "counters.json", {"n": 0, "launches": []})
    state["n"] += 1
    n = state["n"]
    if resume_sid:
        cmd = [claude_bin(), "--bg", "--resume", resume_sid, "--permission-mode", "auto", RESUME_PROMPT]
    else:
        cmd = [claude_bin(), "--bg", "-n", f"eLibrary autopilot {n}", "--permission-mode", "auto",
               NEW_PROMPT + take_stuck_note()]
    r = run(own_scope(n) + cmd, cwd=PROJECT)
    m = re.search(r"backgrounded\s*·\s*([0-9a-f]{8})", r.stdout + r.stderr)
    if not m:
        pause(f"could not start a Claude session: {(r.stdout + r.stderr).strip()[-300:]}")
        return
    short = m.group(1)
    sid = resume_sid
    for _ in range(10):
        a = next((a for a in agents() if a.get("id") == short), None)
        if a:
            sid = a.get("sessionId", sid)
            break
        time.sleep(1)
    if not sid:
        sid = short
    state["launches"] = [t for t in state["launches"] if now() - t < 3600] + [now()]
    write_json(STATE / "counters.json", state)
    set_current({"session_id": sid, "short_id": short, "started_at": now(),
                 "resumed": bool(resume_sid), "n": n})
    if resume_sid:
        s = read_json(session_path(sid), {})
        s.pop("rate_limited_at", None)
        s["last_event"] = "resumed"
        write_json(session_path(sid), s)
    log(f"{'resumed' if resume_sid else 'started'} session {short} (#{n})")
    notify(f"{'Resumed' if resume_sid else 'Started'} session {short}. Open it: claude attach {short}")


# ---------- limits ----------

def limit_wait(t: float) -> float | None:
    """Epoch until which no work may start, or None."""
    lim = read_json(STATE / "limits.json", {})
    waits = []
    for key, cap in (("five_hour", FIVE_HOUR_CAP), ("seven_day", WEEKLY_CAP)):
        w = lim.get(key) or {}
        used, reset = w.get("used_percentage"), w.get("resets_at")
        if used is not None and reset and used >= cap and reset > t:
            waits.append(reset)
    return max(waits) if waits else None


def weekly_wait(t: float) -> float | None:
    """Epoch of the weekly reset while the weekly cap is reached, or None (D-118: the PC may sleep
    while that wait is more than an hour away)."""
    w = read_json(STATE / "limits.json", {}).get("seven_day") or {}
    used, reset = w.get("used_percentage"), w.get("resets_at")
    return reset if used is not None and reset and used >= WEEKLY_CAP and reset > t else None


def keep_awake(on: bool) -> None:
    """D-110: block sleep (not idle, so the display still turns off) while the autopilot is active (never shutdown, so the UPS
    poweroff still works). The inhibitor lives in its own user unit."""
    active = run(["systemctl", "--user", "is-active", AWAKE_UNIT]).stdout.strip() == "active"
    if on and not active:
        run(["systemctl", "--user", "start", AWAKE_UNIT])
        log("keeping the PC awake (sleep blocked; display may still turn off)")
    elif not on and active:
        run(["systemctl", "--user", "stop", AWAKE_UNIT])
        log("PC may sleep again")


def recent_activity(t: float) -> bool:
    """D-128: some Claude session of this project (autopilot or manual) ran a hook lately."""
    return t - read_json(STATE / "activity.json", {}).get("at", 0) < ACTIVE_GRACE


def touch_activity(t: float, sid: str) -> None:
    """D-128: a working session holds the sleep lock whether or not the autopilot is paused, so a
    manual session (or a paused autopilot) never lets the PC fall asleep under it."""
    if t - read_json(STATE / "activity.json", {}).get("at", 0) < TOUCH_EVERY:
        return
    write_json(STATE / "activity.json", {"at": t, "session": sid[:8]})
    keep_awake(True)


def pause(reason: str) -> None:
    keep_awake(recent_activity(now()))
    write_json(STATE / "paused.json", {"reason": reason, "at": now()})
    log(f"paused: {reason}")
    notify(f"Paused: {reason}")


# ---------- subcommands ----------

def cmd_statusline(_args) -> None:
    try:
        data = json.load(sys.stdin)
    except ValueError:
        print("eLibrary")
        return
    t = now()
    sid = data.get("session_id") or "unknown"
    ctx = (data.get("context_window") or {}).get("used_percentage")
    rl = data.get("rate_limits") or {}
    try:
        with locked():
            if rl:
                lim = read_json(STATE / "limits.json", {})
                for key in ("five_hour", "seven_day"):
                    if rl.get(key):
                        lim[key] = rl[key]
                lim["ts"] = t
                write_json(STATE / "limits.json", lim)
            s = read_json(session_path(sid), {})
            s.update(ctx=ctx, ctx_ts=t)
            write_json(session_path(sid), s)
    except OSError:
        pass
    parts = []
    if ctx is not None:
        parts.append(f"ctx {ctx:.0f}%")
    for key, label in (("five_hour", "5h"), ("seven_day", "7d")):
        w = rl.get(key) or {}
        if w.get("used_percentage") is not None:
            parts.append(f"{label} {w['used_percentage']:.0f}% resets {fmt_time(w.get('resets_at'))}")
    cur = current()
    if cur and cur.get("session_id") == sid:
        parts.append("autopilot")
    parts.append(other_sessions_text(sid, t))
    print(" │ ".join(p for p in parts if p) or "eLibrary")


def other_sessions_text(sid: str, t: float) -> str:
    """D-116: '+2 sessions (1 needs input)' for the other Claude sessions on this PC (all projects).
    Only running sessions count (a listed record without a pid is a stopped session whose last
    state can be stale). The listing is cached for 4 s; the status line re-runs every 5 s."""
    cache = read_json(STATE / "agents-cache.json", {})
    if t - cache.get("ts", 0) > 4:
        cache = {"ts": t, "agents": agents()}
        with contextlib.suppress(OSError):
            write_json(STATE / "agents-cache.json", cache)
    rest = [a for a in cache.get("agents", []) if a.get("sessionId") != sid and is_real_session(a)]
    if not rest:
        return ""
    waiting = sum(1 for a in rest if a.get("state") == "blocked" or a.get("status") == "waiting")
    text = f"+{len(rest)} session{'s' if len(rest) != 1 else ''}"
    return text + (f" ({waiting} need{'s' if waiting == 1 else ''} input)" if waiting else "")


def handoff_msg(why: str) -> str:
    return (f"Autopilot: {why}. 85% is a floor, not a cap (D-131): keep working until the step "
            "you are on is finished, even above 85%. Then, at that step boundary, record the exact "
            "resume point in planning/STATUS.md, commit if the gates pass (no push), and run "
            "`python3 -I .claude/autopilot/autopilot.py step-done --note \"...\"` "
            "(add `--wip` if work stays uncommitted) and end your turn. The supervisor then "
            "closes this session and starts a fresh one. Do not start a new step now.")


def cmd_hook(_args) -> None:
    try:
        data = json.load(sys.stdin)
    except ValueError:
        return
    ev = data.get("hook_event_name")
    sid = data.get("session_id") or "unknown"
    t = now()
    if ev != "StopFailure":
        touch_activity(t, sid)
    cur = current()
    auto = bool(cur and cur.get("session_id") == sid)
    s = update_session(sid, last_event=ev, last_event_ts=t)
    ctx = s.get("ctx")

    if ev == "StopFailure":
        update_session(sid, rate_limited_at=t)
        log(f"usage limit hit in session {sid[:8]}")
        return

    if ev == "PostToolUse":
        msgs = []
        if ctx is not None and ctx >= CTX_LIMIT:
            level = int(ctx // 5 * 5)
            if level > s.get("warned_level", 0):
                update_session(sid, warned_level=level)
                if auto:
                    msgs.append(handoff_msg(f"context is at {ctx:.0f}% (limit {CTX_LIMIT}%)"))
                else:
                    msgs.append(f"Context is at {ctx:.0f}% (floor {CTX_LIMIT}%, D-112, D-131). "
                                "Finish the step you are on (going above is fine), then at the "
                                "step boundary: record the exact resume point in planning/STATUS.md, "
                                "commit if the gates pass, then run `python3 -I .claude/autopilot/"
                                "autopilot.py handover --note \"...\"` (add `--wip` if work stays "
                                "uncommitted), tell the owner what was handed over, and end your turn. "
                                "The supervisor closes this session and starts a fresh one.")
        weekly = (read_json(STATE / "limits.json", {}).get("seven_day") or {}).get("used_percentage")
        if auto and weekly is not None and weekly >= WEEKLY_CAP and not s.get("weekly_warned"):
            update_session(sid, weekly_warned=True)
            msgs.append(handoff_msg(f"the weekly usage limit is at {weekly:.0f}% (cap {WEEKLY_CAP}%)"))
        if msgs:
            print(json.dumps({"hookSpecificOutput": {"hookEventName": "PostToolUse",
                                                      "additionalContext": " ".join(msgs)}}))
        return

    if ev == "Stop" and not auto:
        ho = read_json(STATE / "handover.json", None)
        if ho and ho.get("sid") == sid:
            run(["systemctl", "--user", "start", "--no-block", f"{UNIT}.service"])
        return

    if ev == "Stop" and auto:
        if (STATE / "done" / f"{sid}.json").exists():
            run(["systemctl", "--user", "start", "--no-block", f"{UNIT}.service"])
            return
        if not data.get("stop_hook_active") and ctx is not None and ctx >= CTX_LIMIT:
            print(json.dumps({"decision": "block",
                              "reason": handoff_msg(f"context is at {ctx:.0f}%; if the step is "
                                                    "unfinished, continue it first; the handoff "
                                                    "is not recorded yet")}))


def tree_ready(wip: bool) -> str:
    """Refusal text when the main checkout is not ready for a handoff, else ''."""
    top = run(["git", "rev-parse", "--show-toplevel"]).stdout.strip()
    if top and Path(top).resolve() != PROJECT:
        return (f"Refused: run from a worktree ({top}). Fast-forward the current branch of {PROJECT} "
                "to your branch (`git merge --ff-only <branch>`), then run this from the main checkout.")
    if run(["git", "status", "--porcelain"], cwd=PROJECT).stdout.strip() and not wip:
        return ("Refused: the working tree has uncommitted changes. Commit the finished work first, "
                "or pass --wip and describe the uncommitted work in planning/STATUS.md.")
    return ""


def cmd_handover(args) -> None:
    sid = os.environ.get("CLAUDE_CODE_SESSION_ID")
    if not sid:
        print("Refused: CLAUDE_CODE_SESSION_ID is not set; run this from a Claude session's Bash tool.")
        sys.exit(1)
    cur = current()
    if cur and cur.get("session_id") == sid:
        print("This is the autopilot session; use step-done.")
        sys.exit(1)
    if cur and is_alive(find_agent(cur["session_id"], agents())):
        print(f"Autopilot session {cur['short_id']} is already running, so no new session is started. "
              f"Tell the owner to continue there: VS Code task \"Autopilot: follow sessions\" or "
              f"`claude attach {cur['short_id']}`.")
        return
    refusal = tree_ready(args.wip)
    if refusal:
        print(refusal)
        sys.exit(1)
    with locked():
        (STATE / "paused.json").unlink(missing_ok=True)
        if cur:  # the last autopilot session is gone; the handover replaces it
            set_current(None)
        write_json(STATE / "handover.json", {"sid": sid, "at": now(), "note": args.note, "wip": args.wip})
    # D-117: a session that handed over no longer holds the project, so the fresh one is not blocked.
    one = Path.home() / ".claude" / "hooks" / "one-session.py"
    if one.exists():
        run([sys.executable, "-I", str(one), "release", sid])
    log(f"handover from manual session {str(sid)[:8]}: {args.note}")
    print("Handover recorded. End your turn now: once this session is idle, the supervisor closes it "
          "and starts a fresh autopilot session from planning/STATUS.md (shown in the VS Code task).")


def cmd_step_done(args) -> None:
    sid = os.environ.get("CLAUDE_CODE_SESSION_ID")
    cur = current()
    if not cur or cur.get("session_id") != sid:
        print("Not the autopilot session; nothing recorded. In a manual session use `handover`.")
        return
    refusal = tree_ready(args.wip)
    if refusal:
        print(refusal)
        sys.exit(1)
    dirty = bool(run(["git", "status", "--porcelain"], cwd=PROJECT).stdout.strip())
    write_json(STATE / "done" / f"{sid}.json", {"at": now(), "wip": args.wip, "note": args.note,
                                                "dirty": dirty})
    log(f"step done in session {sid[:8]}{' (wip)' if args.wip else ''}: {args.note}")
    print("Step recorded. End your turn now; the supervisor closes this session and starts the next one.")


def cmd_tick(_args) -> None:
    with locked(".tick.lock"):
        tick()


def tick() -> None:
    t = now()
    if (STATE / "paused.json").exists():
        keep_awake(recent_activity(t))
        return
    cur = current()
    listing = agents()
    wait = limit_wait(t)
    weekly = weekly_wait(t)
    session_running = bool(cur and is_alive(find_agent(cur["session_id"], listing)))
    keep_awake(session_running or recent_activity(t) or not weekly or weekly - t < 3600)
    if cur:
        sid = cur["session_id"]
        a = find_agent(sid, listing)
        alive = is_alive(a)
        done = (STATE / "done" / f"{sid}.json").exists()
        s = read_json(session_path(sid), {})
        limited = s.get("last_event") == "StopFailure" and s.get("rate_limited_at")
        if alive and not done:
            # The built-in "continue automatically at usage limit" resumes resets under 24 h.
            # Step in only when the limit has passed and the session is still idle since it.
            if limited and wait is None and t - s["rate_limited_at"] > 600:
                stop_session(cur)
                launch(resume_sid=sid)
                return
            if not (s.get("last_event") == "Stop" and t - s.get("last_event_ts", t) > STUCK_AFTER):
                return
            # D-129: the session ended its turn without step-done and has been idle: it is waiting
            # for something nobody will answer. Replace it instead of waiting for ever.
            if not note_stuck(sid, f"it was idle for {STUCK_AFTER // 60} minutes without step-done."):
                pause("sessions got stuck three times within 6 hours; see the log")
                return
            if below_floor(s):
                # D-131: the context is not full, so keep it: resume the same session.
                log(f"session {sid[:8]} idle without step-done at {s.get('ctx'):.0f}% context; resuming it")
                stop_session(cur)
                launch(resume_sid=sid)
                return
            log(f"session {sid[:8]} idle without step-done; starting a fresh one")
            stop_session(cur)
            set_current(None)
            cur = None
        elif done:
            if alive:
                time.sleep(5)  # let the final turn settle
                stop_session(cur)
            set_current(None)
            cur = None
        elif limited or cur.get("resume_requested"):
            if wait:
                log(f"waiting for the usage limit to reset at {fmt_time(wait)}")
                return
            if other_sessions_in_project(sid, listing):
                return
            launch(resume_sid=sid)
            return
        else:
            owner_exit, _ = transcript_tail(sid)
            if owner_exit:
                pause(f"session {sid[:8]} was ended by the owner (/exit). "
                      "Run `autopilot.py resume` to continue.")
                return
            # D-129: closed without /exit (crash, usage limit, restart): carry on with a fresh one.
            if not note_stuck(sid, "it ended without step-done."):
                pause("sessions ended without step-done three times within 6 hours; see the log")
                return
            if below_floor(s) and not other_sessions_in_project(sid, listing):
                log(f"session {sid[:8]} ended without step-done at {s.get('ctx'):.0f}% context; resuming it")
                launch(resume_sid=sid)
                return
            log(f"session {sid[:8]} ended without step-done; starting a fresh one")
            set_current(None)
            cur = None
    if wait:
        log(f"waiting for the usage limit to reset at {fmt_time(wait)}")
        return
    ho = read_json(STATE / "handover.json", None)
    if ho and t - ho.get("at", 0) > 6 * 3600:
        (STATE / "handover.json").unlink(missing_ok=True)
        ho = None
    if ho:
        a = find_agent(ho["sid"], listing)
        if is_busy(a):
            return  # the handing-over session is still finishing its turn
        listing = [x for x in listing if x.get("sessionId") != ho["sid"]]
    if other_sessions_in_project(None, listing):
        return  # a manual session is open in this project; never run two at once
    counters = read_json(STATE / "counters.json", {"launches": []})
    if len([x for x in counters.get("launches", []) if t - x < 3600]) >= MAX_LAUNCHES_PER_HOUR:
        pause(f"more than {MAX_LAUNCHES_PER_HOUR} sessions started within an hour; check the log")
        return
    launch()
    if ho and current():
        close_handed_over(ho["sid"], find_agent(ho["sid"], agents()))
        (STATE / "handover.json").unlink(missing_ok=True)


def close_handed_over(sid: str, a: dict | None) -> None:
    """D-112/D-118: end the session that handed over. `claude stop` only stops background sessions;
    a session in a terminal is ended with SIGTERM to its process (its conversation is kept)."""
    if a and a.get("kind") == "background":
        run([claude_bin(), "stop", sid[:8]])
        run([claude_bin(), "rm", sid[:8]])
    elif pid_alive(a):
        with contextlib.suppress(OSError):
            os.kill(int(a["pid"]), signal.SIGTERM)
    log(f"closed manual session {sid[:8]} after its handover")


def cmd_pause(args) -> None:
    with locked():
        pause(args.reason or "paused by the owner")


def cmd_resume(_args) -> None:
    with locked(".tick.lock"):
        (STATE / "paused.json").unlink(missing_ok=True)
        cur = current()
        if cur:
            set_current(cur | {"resume_requested": True})
        log("resumed by the owner")
        tick()
    print("Autopilot resumed. It waits while another Claude session is open in this project.")


def cmd_status(_args) -> None:
    print("paused:", read_json(STATE / "paused.json", None))
    cur = current()
    print("current:", cur)
    if cur:
        print("session:", read_json(session_path(cur["session_id"]), {}))
        print("agent:", find_agent(cur["session_id"], agents()))
    lim = read_json(STATE / "limits.json", {})
    for key in ("five_hour", "seven_day"):
        w = lim.get(key) or {}
        print(f"{key}: {w.get('used_percentage')}% resets {fmt_time(w.get('resets_at'))}")
    w = limit_wait(now())
    print("waiting until:", fmt_time(w) if w else "no")
    print("timer:", run(["systemctl", "--user", "is-active", f"{UNIT}.timer"]).stdout.strip())
    print("keep awake:", run(["systemctl", "--user", "is-active", AWAKE_UNIT]).stdout.strip())
    with contextlib.suppress(OSError):
        print("log:\n" + "".join((STATE / "log").read_text().splitlines(True)[-8:]))


def cmd_attach(args) -> None:
    """Attach to the current autopilot session; with --follow, keep following new sessions."""
    attached = None
    stdin_open = True
    while True:
        cur = current()
        live = cur and find_agent(cur["session_id"], agents())
        if live and cur["session_id"] != attached:
            attached = cur["session_id"]
            print(f"\n== autopilot session {cur['short_id']} ==", flush=True)
            subprocess.run([claude_bin(), "attach", cur["short_id"]], cwd=PROJECT, check=False)
            if not args.follow:
                return
            print("\nDetached. Press Enter to re-attach; the next session attaches by itself.", flush=True)
            continue
        if not args.follow:
            print("No autopilot session is running.", read_json(STATE / "paused.json", None) or "")
            return
        if not live:
            paused = read_json(STATE / "paused.json", None)
            wait = limit_wait(now())
            why = (f"paused: {paused['reason']}" if paused else
                   f"waiting for the usage limit reset at {fmt_time(wait)}" if wait else
                   "waiting for the next session")
            print(f"\r{time.strftime('%H:%M')} {why}"[:200].ljust(80), end="", flush=True)
        if stdin_open:
            ready, _, _ = select.select([sys.stdin], [], [], 10)
            if ready:
                if sys.stdin.readline() == "":
                    stdin_open = False  # no keyboard (EOF): only follow new sessions
                else:
                    attached = None  # Enter: re-attach to the same session
        else:
            time.sleep(10)


VSCODE_TASK = {
    "label": "Autopilot: follow sessions",
    "type": "process",
    "command": "/usr/bin/python3",
    "args": ["-I", "${workspaceFolder}/.claude/autopilot/autopilot.py", "attach", "--follow"],
    "isBackground": True,
    "problemMatcher": [],
    "presentation": {"reveal": "always", "panel": "dedicated", "focus": False, "echo": False},
    "runOptions": {"runOn": "folderOpen"},
}


def install_vscode_task() -> str:
    path = PROJECT / ".vscode" / "tasks.json"
    try:
        data = json.loads(path.read_text()) if path.exists() else {"version": "2.0.0", "tasks": []}
    except ValueError:
        return f"{path} is not plain JSON (comments?); add the task by hand: {json.dumps(VSCODE_TASK)}"
    data["tasks"] = [t for t in data.get("tasks", []) if t.get("label") != VSCODE_TASK["label"]] + [VSCODE_TASK]
    write_json(path, data)
    return f"VS Code task written to {path}"


def unit_dir() -> Path:
    return Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config") / "systemd/user"


def cmd_install(_args) -> None:
    d = unit_dir()
    d.mkdir(parents=True, exist_ok=True)
    (d / f"{UNIT}.service").write_text(
        "[Unit]\nDescription=eLibrary autopilot supervisor tick\n\n"
        "[Service]\nType=oneshot\n"
        f"ExecStart=/usr/bin/python3 -I {Path(__file__).resolve()} tick\n"
        "TimeoutStartSec=180\n")
    (d / AWAKE_UNIT).write_text(
        "[Unit]\nDescription=eLibrary autopilot: keep the PC awake while active (D-110)\n\n"
        "[Service]\nType=simple\n"
        "ExecStart=/usr/bin/systemd-inhibit --what=sleep --who=eLibrary-autopilot "
        "--why=Claude-autopilot-is-active --mode=block /usr/bin/sleep infinity\n")
    (d / f"{UNIT}.timer").write_text(
        "[Unit]\nDescription=eLibrary autopilot supervisor timer\n\n"
        f"[Timer]\nOnActiveSec=2min\nOnUnitActiveSec={TICK_MINUTES}min\nAccuracySec=1min\n\n"
        "[Install]\nWantedBy=timers.target\n")
    run(["systemctl", "--user", "daemon-reload"])
    r = run(["systemctl", "--user", "enable", "--now", f"{UNIT}.timer"])
    print(r.stdout + r.stderr or f"installed and enabled {UNIT}.timer (every {TICK_MINUTES} min)")
    print(install_vscode_task())


def cmd_uninstall(_args) -> None:
    run(["systemctl", "--user", "disable", "--now", f"{UNIT}.timer"])
    run(["systemctl", "--user", "stop", AWAKE_UNIT])
    for name in (f"{UNIT}.service", f"{UNIT}.timer", AWAKE_UNIT):
        (unit_dir() / name).unlink(missing_ok=True)
    run(["systemctl", "--user", "daemon-reload"])
    print("timer removed; state kept in", STATE)


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    for name, fn in (("statusline", cmd_statusline), ("hook", cmd_hook), ("tick", cmd_tick),
                     ("resume", cmd_resume), ("status", cmd_status), ("install", cmd_install),
                     ("uninstall", cmd_uninstall)):
        sub.add_parser(name).set_defaults(fn=fn)
    sp = sub.add_parser("step-done")
    sp.add_argument("--wip", action="store_true")
    sp.add_argument("--note", default="")
    sp.set_defaults(fn=cmd_step_done)
    hp = sub.add_parser("handover")
    hp.add_argument("--wip", action="store_true")
    hp.add_argument("--note", default="")
    hp.set_defaults(fn=cmd_handover)
    ap = sub.add_parser("attach")
    ap.add_argument("--follow", action="store_true")
    ap.set_defaults(fn=cmd_attach)
    pp = sub.add_parser("pause")
    pp.add_argument("reason", nargs="?")
    pp.set_defaults(fn=cmd_pause)
    args = p.parse_args()
    args.fn(args)


if __name__ == "__main__":
    main()
