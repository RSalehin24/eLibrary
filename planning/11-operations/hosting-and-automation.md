# Hosting and automation (first host)

Status: DRAFT, DEFERRED (D-140, 2026-12-01; D-145: nothing here is built or requested until the whole stack works locally end to end)

The owner chose one small virtual machine running the Compose stack, with our own Postgres container. A Google Cloud trial ($300 credit, about 90 days) is a possible host, not a dependency: nothing here may be specific to one provider. It sits on top of [environments and CI](environments-and-ci.md), [deployment topology](../04-architecture/deployment-topology.md) and [backup and restore](backup-restore.md), which stay as written; this page says what is still missing to run them on a real machine.

## The host

| Item | Plan |
|---|---|
| Machine | one VM, Linux, x86-64, 2 vCPU and 8 GB memory to start (the ten containers have `mem_limit`s; the sum of limits is checked against the host in `xtask check` before a deploy), 60 GB disk (volumes `pgdata`, `catalog_files`, `ingestion_files`, `identity_files`, `reader_files`, `caddy_data`) |
| Network | only 80 and 443 open to the world (Caddy); SSH on a non-default port from the owner's address or through the provider's tunnel; nothing else published (D-97) |
| Domain and certificate | a real domain name pointing at the VM is needed: Caddy gets its certificate from ACME (the dev stack uses an internal certificate on `localhost`). **The owner supplies the domain.** |
| Secrets | secret files on the VM only (`deploy/secrets`, mode 600, never in an image or the repository); the encrypted secrets bundle of the backup plan is the only copy elsewhere |
| Docker | the Docker engine and the Compose plugin, installed from the distribution; pinned image digests only (`release.env`) |
| First start | the launch runbook: `seed-first-admin`, the first invite, TOTP, then the first ingestion |

## Automation still to build

| Piece | State | Plan |
|---|---|---|
| CI on every push | missing | the PR pipeline of [environments and CI](environments-and-ci.md) (Q1 to Q7, Q10, Q11, tests, plan check) run by a CI runner; `cargo xtask check` is already the whole local gate, so CI calls it. **Decided (D-142): a self-hosted runner on the VM**, as its own user with its own Docker network and project name and no production secrets |
| Image build and registry | missing | build once per merge, tag by git SHA, push to a registry; **decided (D-143): a private registry container on the VM**, digests only; its volume is in the file-volume backup |
| Deploy | missing | the manual-approval sequence already written: pull digests, run `migrate` one-shots (expand phase), `up -d --wait` one service at a time, smoke checks, automatic rollback of the image set (never of data) |
| Scheduled backups | one-shot job exists | a systemd timer on the VM runs the `backup` profile monthly (D-33) and after a release with a destructive migration; encrypted offsite copy with `restic` (D-144, approved); the register entry is written when the `backup` job is changed to call it |
| Restore test | `xtask restore-drill` exists | monthly after each backup, on the same VM into a scratch project name; the result is written to a log the alerts read |
| Ingestion schedule | missing | the `scheduler_tick` job of ingestion (automation settings); runs only after the owner enables it in the console, because the source credential is the owner's |
| Alerts | missing | the minimum: failed backup, failed restore drill, container unhealthy, disk above 80 percent, certificate near expiry, ingestion worker idle with a queue. Delivery is the mail the `notify` service already sends to the owner's address; a second channel is optional and **open** |
| Metrics | not built | `/internal/metrics` in each service (not built); no metrics stack is planned before launch |

## Costs and limits to know

The credit is used up or expires after about 90 days; moving to another provider or to a machine at home means changing only the host, the domain and the offsite backup target. Egress to the source site and to the SMTP relay is the only outbound traffic the stack needs (the container hardening gate Q11 already limits it).

## Order of work

1. Owner: the domain name and the VM (the runner, registry and backup tool are decided: D-142 to D-144).
2. CI first (it needs no host): `cargo xtask check` on every push.
3. Deploy and backup timers on the VM, then one full restore drill before any real data.
4. Alerts, then the ingestion schedule.
