# Annotation refuses while another sheet is unreadable

This change fixes [Issue #189](https://github.com/takurot/Konnect-xai/issues/189).

## Problem

`annotate_schematic` reserves the numbers that the project's other sheets use
before it numbers the target sheet. `inspect_sheets` puts every sheet it cannot
use into `survey.unreadable` and leaves it out of `sources`: a missing or
unreadable file, a file that does not parse or whose root is not `kicad_sch`, a
sheet whose placed symbols cannot be read, and a recursive or too-deep sheet
reference. The numbers on such a sheet are never reserved. The write path still
commits the target and only lowers the outcome to `partial`, so the target can
receive a number (for example `R1`) that the unreadable sheet already holds.
KiCad merges duplicate references in its BOM and netlist without a warning, so
one part disappears.

#165 made every readable sheet a transaction dependency. An unreadable sheet
has no text to depend on, so that fix does not cover this path.

`edit_schematic_component`'s reference rename (`rename_instance_reference`)
already refuses in the same situation.

## Decision

The plan is **blocked** when `survey.unreadable` is not empty and the plan has
at least one assignment. A real (non-dry-run) blocked annotation is refused
right after planning, before `plan_edits` and the preflight, so a blocked plan
always reports `plan_blocked` and never `stale_target`.

- Response: `isError: true`, `error.kind: "plan_blocked"`,
  `error.operation: "annotate_schematic"`, and `error.reasons` with one entry
  per unreadable sheet, `"<sheet path>: <why>"`. The reasons are:
  - `not found` (the file is missing): restore it, or remove the sheet from
    its parent in KiCad.
  - `cannot be read` (any other I/O error): fix the file's permissions.
  - `is not a KiCad schematic` (parse failure or a root other than
    `kicad_sch`): repair it, for example by restoring a backup.
  - `its symbols cannot be read` (`placed_symbols` refused it): repair the
    listed symbol data in KiCad.
  - `referenced recursively from <parent sheet path>` (the sheet is its own
    ancestor) or `nested deeper than 20 sheets below <parent sheet path>`:
    fix the hierarchy in KiCad. A recursive sheet was parsed and its numbers
    are known, but KiCad cannot load a recursive hierarchy, so its instance
    paths are meaningless; the write is blocked for that reason rather than
    for unknown numbers. When the target itself closes the cycle, it is the
    listed sheet; the reason names the parent, which is what to fix.
  The message names the sheets, says the target is unchanged, and says how
  to retry.
- `outcome`: `status: "failed"`, `source: "saved_file"`, `completed: 0`,
  `failed: requested`, and
  `retry = {safe: true, scope: "whole_request", instruction: ...}`. Nothing was
  written, so repeating the call is safe, but it refuses again until every
  listed sheet is fixed. The instruction starts "Do not repeat this call until
  each sheet in error.reasons is fixed", lists the fixes above, and then says
  to run `annotate_schematic` again with the same arguments.
- Unreadable entries are keyed by canonical path, so one file reached through
  two spellings is listed once. `other_sheets_unreadable` stays an array of
  sheet paths (the caller's spelling).
- `dry_run: true` and runs with nothing to assign are not writes and keep
  their current shape (`isError: false`, `status: "partial"` when any sheet is
  unreadable). Every success body gains two fields in the style of #84's dry
  run: `plan_status` (`"blocked"` exactly when the real run would be refused,
  else `"ready"`) and `blocking_reasons` (equal to the refusal's
  `error.reasons` when blocked, else empty). The dry-run message says that a
  real run would be refused.
- When sheets are unreadable and the response's `outcome.retry` would ask for
  another call (including `resolve_duplicates: true`, which would now be
  refused), the unblock instruction above replaces it.
- With the refusal in place, a written result can no longer have unreadable
  sheets, so its `partial` branch for "some other sheets could not be read" is
  removed.

### Ownership refusals (found while writing the Red tests)

A missing or unparseable sheet usually stops the call earlier:
`resolve_schematic_ownership` cannot prove ownership of an incomplete
hierarchy, so `select_project` returns `invalid_argument` (field `project`)
without naming the broken sheet. With an explicit `project`, that refusal is
skipped and the call reserves only the target file's own numbers, so the
issue's duplicate is written with a `complete` outcome. Both paths change:

- Without `project`, the refusal keeps its kind and field, and its reason
  appends `These sheets could not be read: <reasons>` from surveying each
  candidate `.kicad_pro` (beside or above the schematic) whose stem is a
  project the instance records name. That message drops the "Pass project"
  hint, since naming a project cannot reveal the sheets' numbers.
- Recovery actions (which go through `edit_schematic_component` and need
  proven ownership) are offered only when ownership is proven or no
  `.kicad_pro` is near, not for a project surveyed only because it was named.
- With `project` and unproven ownership, when exactly one candidate
  `<project>.kicad_pro` exists it becomes the project file, so its sheet tree
  is surveyed and an unreadable sheet blocks the write as above. With no or
  several such files the old behavior (only the target's numbers) is kept.
  Surveying the named project reserves at least as many numbers as before, so
  this cannot introduce a duplicate. If that `.kicad_pro` itself cannot be
  read, the call returns the same ownership refusal naming it
  (`is not a readable KiCad project`) instead of writing; the default call's
  refusal lists it the same way (code review of #202).

There is no override argument. Konnect cannot prove that a number is free on a
sheet it cannot read: a corrupted file may hold any reference, and a missing
file that is restored later brings its references back. An override would
re-create exactly the duplicate this issue reports. The caller's way out is to
make the sheet readable or remove the broken sheet reference in KiCad.

Error kind choice: `plan_blocked` is documented as "a valid request produced a
plan, but applying that plan would be unsafe; the same reasons are exposed by
dry-run planning". That matches this case. `stale_target` (used by `refused`)
means the target's own state disagrees with the plan, and `conflict` means a
concurrent change that a plain retry resolves; neither fits.

`rename_instance_reference` keeps its existing plain-text refusal; changing it
is out of scope.

## Out of scope

- Detecting duplicates that already exist across sheets.
- Any change to how sheets are discovered or which files count as unreadable;
  only the recorded data grows (a reason per sheet, keyed by canonical path).
- Giving `rename_instance_reference`'s plain-text refusal the same kind; a
  follow-up issue tracks that.

## Acceptance criteria

1. With another sheet of the project unreadable (corrupted, missing, not a
   schematic), a real annotation that has assignments writes nothing, returns
   `plan_blocked` naming each unreadable sheet with a reason, an outcome of
   `failed` with a safe whole-request retry and an instruction, and leaves the
   target byte-identical.
2. The issue's scenario: sheet `b` holds `R1`, `b` becomes unreadable, and
   annotating sheet `a` never saves `R1` on `a`.
3. After the sheet is repaired, the same call succeeds and does not reuse a
   number from the repaired sheet.
4. A dry run with an unreadable sheet reports `plan_status: "blocked"` and
   `blocking_reasons` equal to the real run's `error.reasons`, writes nothing,
   and is not an error. Readable projects report `plan_status: "ready"` and
   empty `blocking_reasons`.
5. Each reason is reported: missing file, unparseable file, unreadable
   symbols, and a recursive reference (including the target closing the
   cycle). For a missing or unparseable sheet the default call's ownership
   refusal names the sheet, and a call naming `project` returns
   `plan_blocked`.
6. `docs/API_MIGRATIONS.md` has its own section that states the contract
   change (a real run that returned `isError: false`, `partial`,
   `written: true` now returns `isError: true`, `plan_blocked`, `failed`) and
   the new `plan_status` / `blocking_reasons` fields; `tool-directory.md` and
   the bundled `kicad-schematic` skill describe it.

## Tests

Unit tests in `sch_annotate.rs` on the `concurrent_annotate` fixture (KiCad
10.0.8-saved): annotate `b` to `R1`, then make `b` unparseable (and, in a
second case, delete it); annotate `a` and assert criteria 1 and 2, then
restore `b` and assert criterion 3. A dry-run test covers criterion 4 and
compares its `blocking_reasons` with the real run's `error.reasons`. Criterion
5 adds a `b` whose instance row has no `(reference ...)`, a `b` holding a
sheet that points at `b` itself (an other-sheet cycle), and an `a` holding a
sheet that points at `a` (the target closing the cycle), annotating `a` each
time. The depth limit has no dedicated test; it shares the code path and the
reason format with recursion. Each
test must fail on the current code for the intended reason (Red), and must fail
again with the guard removed.

E2E: drive the real stdio server against KiCad 10's `kicad-cli` with the same
project. Before the fix, show that the write lands and `kicad-cli sch export
bom` on the repaired project lists one merged `R1` row. After the fix, show the
refusal, an unchanged `a.kicad_sch`, and a BOM with two rows after repair and
rerun.
