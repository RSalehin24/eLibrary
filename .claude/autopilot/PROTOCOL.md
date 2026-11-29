# Autopilot protocol

Sessions started by the supervisor (`autopilot.py`, decisions D-104 to D-118, I-29) follow this protocol on top of `CLAUDE.md`.

## Steps per session (D-130)

1. Read `planning/STATUS.md` only, then just the documents the next step needs.
2. Do one step at a time: one coherent slice that ends with green gates and a commit, such as one route group with its tests, one migration with its constraint tests, or one plan stage. After a committed step, start the next unblocked step in the same session; the session ends only at the handoff below. 85% context is a floor, not a cap (owner, D-130, D-131): a new session never starts below it, and a step that is unfinished at 85% is finished first, even well above 85%.
3. Decisions: ask with `AskUserQuestion` (CLAUDE.md rule) and wait for the answer. Never assume one. Record each answer in the main checkout's `planning/DECISIONS.md` right away, with the next free number there (I-29: an answer kept only in a worktree was lost on interruption and its number collided). The owner sees the session in the VS Code task "Autopilot: follow sessions" (D-109) or with `claude attach <id>`.
4. UI work (D-104): design it in Figma first and get the owner's approval through `AskUserQuestion` before you write any UI code. While a design waits for approval, continue with backend work.
5. Work in the main checkout on its current branch. The next session reads `STATUS.md` from there, so a worktree's commits must be fast-forwarded onto that branch before `step-done`, which refuses to run from a worktree. Never move the session itself into a worktree (I-29). Subagents may use worktrees for isolation, but their results must be merged back the same way.

## The handoff (at 85% context or more and a finished step, or when no unblocked step is left)

1. Update `planning/STATUS.md` so a cold session can resume: what was done, the exact next action, anything left unverified. Update other affected plan docs and `DECISIONS.md` in the same change.
2. Run the relevant gates (`cargo xtask check`, `python3 planning/tools/check_plan.py`) in a background subagent on a snapshot copy, and keep working meanwhile (D-114), under the resource limits in CLAUDE.md. Decision questions carry full context (D-111).
3. Commit on the current branch with a small imperative message (D-107). Never push, force-push or rewrite history.
4. Run `python3 -I .claude/autopilot/autopilot.py step-done --note "<one line>"`, then end your turn without starting more work. The supervisor closes this session and starts a fresh one.

## Early handoff

When a hook reports that context has reached 85% (D-130, was 75% in D-106; a floor, D-131), finish the step you are on (going above 85% is fine), do not start another step, and do the handoff at that step boundary. When the weekly limit has reached 99% (D-108), stop at the next safe point and do the handoff. If the step is unfinished and the gates do not pass, leave the work uncommitted, describe it precisely under "Next action" in `STATUS.md`, and run `step-done --wip`.

## Usage limits

The built-in "continue automatically at usage limit" resumes this session when a limit resets within 24 hours. For a longer wait, such as the weekly limit, the supervisor resumes the same session after the reset. Do not try to work around a limit.

## When you are blocked (D-129)

- Nobody answers questions while the owner is away: a background session that ends its turn on a question is replaced after 15 minutes. If a decision is needed, write it in `planning/04-architecture/open-decisions.md` (question, options, recommended option), commit it, and take the next unblocked step of `STATUS.md` instead of stopping.
- Never create or enter a git worktree (`git worktree add`, `EnterWorktree`, `isolation: worktree`): a worktree session cannot touch the main checkout, cannot run `step-done`, and does not see the git-ignored `.claude/settings.local.json`. If the harness reports "This session is isolated in the worktree ...", stop work, say so in `STATUS.md` and end the turn without `step-done`; the supervisor starts a fresh session.
- A session that ends its turn and stays idle 15 minutes, or ends without `step-done`, while its context is below 85% is resumed (same session, same context) and not replaced by a fresh one (D-131). Do not end your turn between steps: keep chaining.
- A denied command is not a puzzle to get around: do something else useful, or record what was denied in `STATUS.md` ("Seen but not done") for the owner.
