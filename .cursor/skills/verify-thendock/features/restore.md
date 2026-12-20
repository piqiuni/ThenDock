# Restore

Preview a historical observation without opening anything.

## Sub-features
- `denied`, `view-only`, `cancel`.

## How to get to it (user POV)
Use `thendock preview-restore` with the observation ID. Stop before confirmation.

## Driving it with CLI
Preconditions: isolated seed. Use the default restricted principal for denial;
view-only requires a separate synthetic principal with restore permission.

- **Denied:** `cli('preview-restore','--agent-id','verify','--observation-id','obs-0')`; capture the permission error, not just a nonzero exit.
- **Preview:** repeat with the authorized test principal. Require a non-executable disposition with a reason for the missing target.
- **Cancel:** discard the plan without calling `confirm-restore`. Compare process and window inventory before and after preview in an isolated test desktop; no launch or navigation is allowed.

## Gotchas
The default seed lacks an authorized restore principal and positive RestoreTarget.
Fail any requested positive journey without those fixtures. A denied preview is not a successful restore.
