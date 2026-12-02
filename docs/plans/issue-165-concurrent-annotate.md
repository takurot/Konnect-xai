# Concurrent annotation across sheets of one project

This change fixes [Issue #165](https://github.com/takurot/Konnect-xai/issues/165).

## Problem

`annotate_schematic` reads the project's other sheets, reserves the numbers
they use, plans the target sheet's numbers, and writes the target with
`write_atomic_if_unchanged`. That writer compares only the target file. When
two sessions annotate two different child sheets of one project at the same
time, each plan reserves numbers from a state of the other sheet that is
already stale when it writes. Both writes pass their own target check, both
calls return `complete` with `written: true`, and both sheets store `R1`.
KiCad merges the duplicate in its BOM, so one part disappears.

## Decision

Commit the annotation through
`konnect_sexp::transaction::commit_file_transaction_with_dependencies`, with
the target sheet as the only transition and every other file the plan read as
a dependency: each consulted sheet with the exact text the plan used, plus the
`.kicad_pro` when the project owns the sheet. This is the commit that
`edit_schematic_component`'s reference rename and the placement inventory in
`sch_references.rs` already use.

The transaction locks the target and all dependencies through Konnect's
per-document lock files in sorted path order, then compares every dependency
with its planned text before it writes the journal or the target. Two sessions
annotating two sheets of one project therefore lock the same set of files and
run one after the other. The second one finds the first one's sheet changed
and stops before writing anything.

What the commit passes:

- The target is the canonical sheet path. Konnect's lock identity uses the
  file name as given, so a differently spelled path would take another lock.
- Dependencies are every entry of the survey's `sources` except the target,
  with the text the plan read, plus the `.kicad_pro` text when a project owns
  the sheet. The survey already reads the root and every reachable sheet, so a
  sheet added to the root concurrently changes the root and is caught.
- The journal root is the project directory (the `.kicad_pro`'s parent) when
  the project owns the sheet and the sheet lies inside it, as
  `sch_references.rs` does. The journal records only the target, and recovery
  reapplies a pending entry without re-checking dependencies. With one journal
  root per project, a later annotation of any sheet recovers an interrupted one
  first and then sees its sheet changed. With per-sheet roots, the interrupted
  write could land after another sheet took the same number. A loose schematic
  uses its own directory. A project sheet stored outside the project directory
  (for example `../shared/x.kicad_sch`) also uses its own directory, because
  a transaction target must lie inside its journal root. That layout keeps the
  weaker recovery guarantee; the live locks and dependency check still apply.

Alternatives considered:

- A new project-level lock held from survey to commit. It serializes the whole
  call, including reads, and adds a second lock type that every other
  reference writer would also have to take. The per-document locks already
  serialize every Konnect writer that touches these files, including
  single-file writers that do not know about annotation.
- Re-planning inside the call when the check fails. Under contention a re-plan
  can lose again, so the conflict result is still needed. A caller rerun is
  explicit and cheap. This can be added later without changing the contract.

Interaction with the KiCad editor lock (#27). The single-file writer and the
transaction both refuse to replace a target whose `~<name>.kicad_sch.lck`
exists. The transaction can raise that refusal after its journal is persisted,
when recovery may still complete the write later, so annotation keeps reporting
it as an uncertain outcome, as it does today. Dependencies are read, not
written, so an editor lock on another sheet does not block the call, the same
as before. A sheet KiCad changes while open is still caught by the content
comparison.

Konnect's own document locks live in the Konnect state directory. Two servers
that use different `KONNECT_STATE_DIR` values do not share them. Their content
checks still run, so only the short window between the dependency check and the
target rename stays unserialized between them.

## Result contract

- Success is unchanged: distinct numbers, `outcome.status: "complete"` and
  `written: true`, with counts from the readback.
- A dependency that changed after planning returns `isError: true`,
  `error_kind: "conflict"` with the changed file in `paths`,
  `outcome.status: "failed"`, `completed: 0`, and
  `outcome.retry = {safe: true, scope: "whole_request", instruction}` telling
  the caller to run `annotate_schematic` again so the numbers are planned from
  the current sheets. The message says this annotation was not written. It does
  not say nothing changed, because the transaction first completes any
  interrupted earlier transaction in the project.
- Only a `Conflict` whose path is a dependency maps to this result. The
  transaction never raises one naming the target. Any other `Conflict` stays
  uncertain, in case an injected or future writer raises it after replacing
  the file.
- Any other persistence error, including the editor lock, keeps the existing
  `mutation_outcome_uncertain` result with `inspect_before_retry`, because it
  can happen after the journal or the target was written.

The transaction raises `SexpError::Conflict` only before its journal is
persisted: from the dependency check, from a dependency whose directory is
gone, and from the interrupted-journal check below. Its tests
`a_changed_project_input_blocks_every_write`,
`a_dependency_whose_directory_is_gone_is_a_conflict` and
`a_journal_interrupted_after_the_recovery_scan_blocks_a_commit_that_reads_its_file`
pin that: no file changes and no journal of this call remains. Annotation maps only that error to the not-written conflict.

Known pessimistic cases stay uncertain: a target changed between read and
commit (two sessions on the same sheet) raises `TransactionConflict` before
the journal is written, and an unrelated stuck journal in the project blocks
the commit until it is resolved. Both were uncertain or unaffected before;
the stuck journal is new for annotation and its message names the journal.

Three transaction fixes keep the retryable result honest under contention (found
in PR review):

- Recovery reads a journal, then waits for its target locks. If the journal's
  own commit finishes meanwhile, it removes the journal before releasing the
  locks. Recovery now treats a journal that is gone, before or after the wait,
  as already finished. Before, the losing session failed with an I/O error and
  reported an uncertain outcome although nothing was written.
- A dependency deleted or renamed between plan and commit used to fail
  canonicalization with an I/O error. Its parent is now canonicalized instead,
  so the content check reports it as a conflict. When the parent directory is
  gone too, the dependency is reported as a conflict directly.
- Recovery scans for journals before the locks are taken. A sibling commit can
  persist its journal after that scan and then fail before replacing its
  file, leaving the file at its before image. The dependency check would pass,
  and the next recovery would replay the sibling's write over a plan made
  without it, which is the same duplicate. With the locks held, the commit now
  refuses with a conflict when any active journal names a file it locked. No
  live commit can own such a journal at that point. Annotation surveys the
  sheets before its commit runs recovery, so the first rerun still plans from
  the sibling's before image, completes the sibling's journal, and returns the
  conflict again. The run after that plans from the completed state. The
  conflict message says a transaction may be pending and to repeat while the
  conflict is returned. Annotation does not recover before its survey because
  a dry run must not write.
  The annotation-level path is covered by the interleaving test's identical
  `Conflict` shape. A tool-level test of a pending sibling journal is not
  added: konnect-core cannot create one without the journal's private
  format. The reference rename's own journal root is tracked in #197.

`.kicad_pro` is a dependency, and KiCad rewrites it while the project is open.
That can produce a retryable conflict while KiCad saves settings, which is the
honest answer when the plan's project input changed.

Dry runs and calls with nothing to assign do not write and are unchanged.

## Scope

- `crates/konnect-core/src/tools/sch_annotate.rs`: annotation commit and
  result mapping.
- `crates/konnect-sexp/src/transaction.rs`: the three fixes above, with tests.
  This also covers the placement inventory in `sch_references.rs`, which
  commits the same way.
- No change to `crates/konnect-sexp/src/writer.rs` (#182 edits it in
  parallel).
- `docs/API_MIGRATIONS.md`: the new conflict result.

Out of scope: project-wide annotation (#463), duplicates that already exist
across sheets before the call, and sheets the survey cannot read. Annotation
already writes with a `partial` outcome and `other_sheets_unreadable` when a
sheet cannot be read, so their numbers are not reserved. That predates this
issue and changes the tool contract, so it is tracked in
[#189](https://github.com/takurot/Konnect-xai/issues/189).

## Acceptance and tests

1. Deterministic regression in `sch_annotate.rs`. A project with a root and two
   child sheets, each holding one `Device:R` saved as `R?`. Sheet A's
   annotation is interleaved through a hook that runs after planning and
   before the real commit, while A holds no lock: a second annotation of sheet
   B runs to completion, then A commits through the production commit. Before the fix both sheets store `R1`.
   After it, A returns the retryable conflict with sheet B in `paths`, A's file
   is byte-identical, and rerunning A stores `R2`. No reference is duplicated
   across the project.
2. An ignored real-kicad-cli test (`KICAD_CLI`, like the other live tests)
   exports the BOM of the root after the interleaving and the rerun, and
   expects the two rows of `distinct.bom.csv`.
3. Fixtures built through Konnect's tools and re-saved by `kicad-cli sch
   upgrade`, with a README recording how.
4. Real-server drive, 30 rounds: two independent `konnect` stdio servers
   sharing one explicit `KONNECT_STATE_DIR`, both initialized before either
   call is sent, annotate the two sheets at the same moment, repeated over
   many rounds. Every round, after any rerun the responses ask for, ends with
   distinct references in both files, and `kicad-cli sch export bom` on the
   root lists two rows. The pre-fix binary is driven the same way as
   supporting evidence; the race is nondeterministic, so the report records
   how many rounds showed the duplicate. Test 1 is the deterministic
   before/after proof.
5. The uncertain path keeps its test.
