# Open decisions (need the owner's answer)

Status: DRAFT

Each decision blocks a named gate. A recommendation is given so a "yes" is enough. Answered decisions move to [DECISIONS](../DECISIONS.md). Questions are asked as selectable questions (see CLAUDE.md). Source: `_replan/open-points.md` (raised by plan writers 2026-11-19); not decided here.

| ID | Decision | Options | Recommendation | Blocks |
|---|---|---|---|---|
| Q-11 | Which CI runner runs `cargo xtask check` on every push ([hosting plan](../11-operations/hosting-and-automation.md))? | (a) a hosted CI service (needs the repository on that service) (b) a self-hosted runner on the VM (c) a self-hosted runner on a second machine | (b): no code leaves the owner's machines, and the gate already needs Docker, Java and the tools that the VM has; the cost is that CI and production share a machine until a second one exists | CI, image build |
| Q-12 | Where do release images live (registry)? | (a) the cloud provider's registry (b) a private registry container on the VM (c) the CI service's registry | (b) with the VM as the only consumer, unless Q-11 chooses a hosted service, then (c): fewest accounts to hold secrets for | deploy |
| Q-13 | Backup encryption and offsite copy tool (dependency decision, [backup plan](../11-operations/backup-restore.md)) | (a) `age` for encryption plus `rclone` to a bucket (b) `restic` (encryption, dedup and bucket upload in one tool) (c) `pg_dump` plus the provider's own bucket encryption only | (b): one tool for encryption, versioning and offsite, with a restore test of its own; needs a register entry and the owner's approval of the package | scheduled backups, restore drill |

