# Testing

## Unit and integration tests

`cargo test --workspace` runs everything that needs no server. The live tests in
`crates/mm-api/tests/live.rs` return early (and pass) unless `MM_LIVE_URL` is set.

## Live tests against Mattermost 11.4

`scripts/test-server.sh up` starts `mattermost/mattermost-preview:11.4.0` as the
container `mm-test` on port 8065 (first start can take a couple of minutes) and
seeds it through `mmctl --local`. Seeding is idempotent. `scripts/test-server.sh down`
removes the container.

```
scripts/test-server.sh up
MM_LIVE_URL=http://localhost:8065 cargo test -p mm-api --test live
```

Test-only credentials (local container only):

| User     | Password          | Notes                         |
|----------|-------------------|-------------------------------|
| admin    | `Admin-Passw0rd!` | system admin                  |
| alice    | `Alice-Passw0rd!` | regular user                  |
| mfauser  | `Mfa-Passw0rd!!`  | TOTP MFA active (secret not kept) |

Team: `test` (all three users are members). The container's local socket works,
so you can post without a session:
`docker exec mm-test mmctl --local post create test:town-square --message hi`.

### Findings against 11.4.0

- Login without an MFA token for an MFA-enrolled user returns 401 with error id
  `mfa.validate_token.authenticate.app_error`, which matches `MFA_REQUIRED_ERROR_ID`.
  Verified live (`live_mfa_error_id`); no constant change was needed.
- MFA enrolment requires `ServiceSettings.EnableMultifactorAuthentication=true`;
  the script sets it and activates TOTP via `/users/{id}/mfa/generate` + `PUT /users/{id}/mfa`.
- The preview image does not pre-create admin or team; local mode needed
  `MM_SERVICESETTINGS_ENABLELOCALMODE=true` (set by the script).
- No API mismatches were found: login, teams, channels, post creation and the
  WebSocket `posted` event all worked unchanged.

## Manual smoke results

To be filled in by hand with `cargo run --release -p mm-desktop` against the container.

| Check | Result | Notes |
|-------|--------|-------|
| Log in as alice; see team and channels; read and send messages | | |
| Post as admin in the web UI (localhost:8065); appears live | | |
| `docker network disconnect bridge mm-test`: status shows Reconnecting; post `missed` via mmctl while cut off; reconnect: appears exactly once | | |
| Restart app: login skipped | | |
| Revoke alice's sessions in web UI, restart: expired notice | | |
| Sign out: keychain entry gone | | |

## RSS baseline

Idle RSS after 2 minutes with town-square open (`ps -o rss= -p <pid>`). Starting
point for the ~150 MB target, not a gate.

| Date | Build | RSS (KB) |
|------|-------|----------|
| | | |
