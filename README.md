# 1claw-policy-as-code

Who can read which secret shouldn't depend on who last clicked around in a dashboard. Claw Plan keeps your [1Claw](https://1claw.co) vaults, agents and access policies in a `1claw.yaml` file in your repo, and works like `terraform plan` / `apply`: it diffs the file against the live org, shows the plan, and applies it in a safe order. It's a **CLI and GitHub Action** (plan on pull requests, apply on merge) and a **desktop app** with a YAML editor, live plan and an access matrix.

![Plan](docs/screenshots/plan.png)

## What it does

- **One file for access.** Vaults, agents and their policies, with agents referenced by name, not by id:

  ```yaml
  vaults:
    production:
      policies:
        - agent: deploy-bot
          path: db/**
          allow: [read]
        - agent: deploy-bot
          path: stripe/**
          deny: [read, write]
  agents:
    deploy-bot:
      vaults: [production]
  ```
- **Plan.** A colored `+` / `~` / `-` diff grouped by vault and agent: create vault, create agent, add / change / remove policy, enable or disable an agent, change an agent's vaults, scopes or expiry. `claw-plan plan` exits with 2 when there are changes, like `terraform plan -detailed-exitcode`.
- **Drift detection.** A policy that someone added in the dashboard for an agent the file manages shows up as `- remove policy ... (drift)`. A nightly plan with `fail-on-changes` turns that into a failed check.
- **Apply in a safe order.** Vaults, then agents, then deny policies, then the rest, removals last. It stops at the first error. A `PATCH /v1/agents/{id}` that 1Claw holds for approval (202) is reported as "queued", not as a failure.
- **New agent keys are shown once.** 1Claw returns an agent's API key only when it's created. Claw Plan prints it once, or writes it to a `0600` file with `--keys-out`, and never stores it. In CI the keys are masked in the log.
- **Import.** `claw-plan import > 1claw.yaml` writes the file from the live org, so adopting it is one command. Planning right after an import shows no changes.
- **Lint, offline.** Unknown agents, allow and deny overlapping at the same priority, `**` with write or delete, expired entries, typos in field names (`polices:`), bad permissions or dates, duplicates. With line numbers.
- **Leaves the rest alone.** Vaults that aren't in the file are never touched. Agents and policies outside the file are listed as "left alone" unless you set `prune: true`.
- **Who can access what.** An agents × path patterns matrix worked out from the file with 1Claw's rules (highest priority wins, deny beats allow at the same priority), in the app and as `claw-plan who`.

| | |
|---|---|
| ![Access](docs/screenshots/access.png) | ![Lint](docs/screenshots/lint.png) |
| Who can access what, from the file | Lint while you type, click a warning to jump to it |
| ![Confirm](docs/screenshots/confirm.png) | ![Keys](docs/screenshots/keys.png) |
| Apply, with what takes access away listed first | New agent keys, shown once |
| ![Log](docs/screenshots/log.png) | ![Light](docs/screenshots/light.png) |
| Apply log, with a change waiting for approval | Light theme |

*(screenshots use a fake local 1Claw server)*

## The file

```yaml
prune: false              # true: also remove agents and policies not in this file

vaults:
  production:             # created if it doesn't exist
    description: live keys
    policies:
      - agent: ci-runner          # or `user: <user id>`
        path: ci/*                # * one segment, ** any depth, ? one character
        allow: [read]             # or deny: [...]; read, write, delete, list
        priority: 0               # higher wins; at the same priority deny wins
        expires_at: 2027-06-30    # optional, date or RFC 3339

agents:
  ci-runner:
    description: github actions
    vaults: [production]          # empty = every vault in the org
    scopes: []
    active: true                  # false disables the agent
    expires_at: 2027-12-31
```

What Claw Plan owns:

- vaults listed in the file (it never deletes a vault, a vault holds secrets)
- agents listed in the file, and every policy on them inside those vaults: a policy on `ci-runner` that isn't in the file gets removed
- with `prune: true`, also agents that aren't in the file and any other policy in the file's vaults (user policies, policies on unlisted agents)

New agents are created with `skip_default_policy: true`, so the file stays the whole truth about their access. A full example is in [examples/1claw.yaml](examples/1claw.yaml).

## CLI

```sh
claw-plan import > 1claw.yaml      # start from what's live
claw-plan lint                     # offline
claw-plan plan                     # exit 0 = no changes, 2 = changes, 1 = error
claw-plan apply                    # asks for "yes"
claw-plan apply --auto-approve --keys-out agent-keys.env
claw-plan who                      # access matrix from the file
claw-plan                          # the app (or: claw-plan path/to/repo)
```

```
vault production
  ~ change policy  deploy-bot  deny read, write on stripe/**
      permissions: [read] -> [read, write]
  + add policy  ci-runner  allow read on ci/*
  - remove policy  billing-worker  allow read, write on legacy/**  (drift)
      not in the file, added outside it

agent old-scraper
  ~ disable agent old-scraper
      active: true -> false

agent report-bot
  + create agent report-bot
      vaults: [analytics]
      a new API key is shown once after apply

left alone (not in the file, set prune: true to remove):
  ? vault sandbox (1 policy), not in the file

Plan: 4 to add, 6 to change, 1 to remove.
```

Needs `ONECLAW_API_KEY` (a `1ck_` user key that can manage vaults, policies and agents). `ONECLAW_BASE_URL` points it somewhere else.

## GitHub Action

`.github/workflows/1claw.yml` ([examples/workflow.yml](examples/workflow.yml)):

```yaml
name: 1claw access
on:
  pull_request:
    paths: [1claw.yaml]
  push:
    branches: [main]
    paths: [1claw.yaml]
  schedule:
    - cron: "23 7 * * *"   # daily drift check

permissions:
  contents: read
  pull-requests: write

jobs:
  plan:
    if: github.event_name != 'push'
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: Codrax/1claw-policy-as-code@main
        with:
          api-key: ${{ secrets.ONECLAW_API_KEY }}
          command: plan
          fail-on-changes: ${{ github.event_name == 'schedule' }}

  apply:
    if: github.event_name == 'push'
    runs-on: ubuntu-latest
    environment: 1claw   # add required reviewers here for a manual gate
    steps:
      - uses: actions/checkout@v4
      - uses: Codrax/1claw-policy-as-code@main
        with:
          api-key: ${{ secrets.ONECLAW_API_KEY }}
          command: apply
```

On a pull request the plan goes into the step summary and a PR comment (a ` ```diff ` block, so additions are green and removals red). Inputs: `api-key`, `command` (`plan` or `apply`), `file` (default `1claw.yaml`), `comment` (default `true`), `fail-on-changes` (default `false`), `keys-out`, `base-url`. Outputs: `changes`, `summary`.

The action builds the CLI without the GUI (`--no-default-features`), so the runner doesn't need graphics libraries. Agents created by CI have their keys masked in the log; set `keys-out` if you want to pick them up in a later step, or create new agents with a local `claw-plan apply`.

## The app

Open a `1claw.yaml` or a repo folder. The left side is the YAML with highlighting and lint results (lines with problems are tinted, click one to jump). The right side has the plan as cards per vault and agent, the access matrix, and the apply log. The plan updates as you type; Refresh reads the org again. Apply asks first and lists what takes access away. Import replaces the editor with the live org.

The API key is only saved with "Remember me" (settings file, `0600`).

## 1Claw endpoints it uses

| What | Endpoint |
|---|---|
| sign in | `POST /v1/auth/api-key-token` (or `agent-token` for `ocv_` keys) |
| read the org | `GET /v1/vaults`, `GET /v1/agents`, `GET /v1/vaults/{id}/policies` |
| create a vault | `POST /v1/vaults` |
| policies | `POST /v1/vaults/{id}/policies`, `PUT /v1/vaults/{id}/policies/{policy_id}`, `DELETE /v1/vaults/{id}/policies/{policy_id}` |
| create an agent (one-time key) | `POST /v1/agents` with `skip_default_policy`, `vault_ids`, `scopes`, `expires_at` |
| enable / disable / change an agent | `PATCH /v1/agents/{id}` (`is_active`, `vault_ids`, `scopes`, `expires_at`; a 202 means it's waiting for approval) |
| prune agents | `DELETE /v1/agents/{id}` |

## Building

```sh
cargo build --release                        # CLI + app
cargo build --release --no-default-features  # CLI only
cargo test
```

The app needs `libxkbcommon-dev libgl1-mesa-dev libwayland-dev` on Linux.

```
src/
  model.rs   the YAML model, import, tidy output (unit tested)
  lint.rs    offline checks with line numbers (tested)
  plan.rs    diff, apply order, apply, text / markdown rendering (tested)
  access.rs  glob matching, policy evaluation, the access matrix (tested)
  api.rs     1Claw client
  cli.rs     plan / apply / import / lint / who
  app.rs ui.rs  the desktop app (feature "gui")
action.yml   the GitHub Action
examples/    a sample 1claw.yaml and workflow
```

MIT licensed.
