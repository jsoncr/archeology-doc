## Agent context (archeology-doc)

This project is documented with **archeology-doc**. The knowledge lives in
`{{ knowledge_dir }}/` (Obsidian-compatible Markdown vault).

### When starting a session

1. Read `{{ knowledge_dir }}/00-overview.md`.
2. Read the stable memory: `{{ knowledge_dir }}/memory/facts.md`, `conventions.md`,
   `decisions.md` and `open-questions.md`.
3. Review the open findings in `{{ knowledge_dir }}/findings/` (`state: open`).
4. Before changing a zone of the code, run `adoc context <path> --format markdown`
   (or `--format json`): its notes, open findings, tests and dependencies in one call.

### When changing code

Keep the documentation up to date in the same session, without rebuilding the plan:

1. Before touching a zone, `adoc context <path>` (see above).
2. When the change is done, run `adoc sync`. What it does depends on whether
   the project uses versioned tracking (manifests in `archeology-doc.tracking/`):
   - Without tracking: it marks `status: stale` only the notes that cite the
     files you changed, reopens their tasks and creates `UPD-<module>` tasks
     for new code that no note cites.
   - With tracking: it does not mark `stale`; from the changes already
     committed in git it creates a batch of `UPD-<scope>-…` tasks, one per
     destination note. If the project has several scopes (e.g. `backend` and
     `frontend`), use `adoc sync --scope <scope>`.
3. For each note marked `stale`: fix what changed, update `sources` with
   `path:line` and `updated`, and set it back to `status: draft`.
4. For each `UPD-…` task: document the `# Read` files in the `# Produce` note
   (and add them to `sources`) or leave it for `adoc inspect`. In a batch task,
   also record the evidence that `# Verification` asks for.
5. Close each task you resolved with `adoc task done <id>` (it validates the note).
   Do not run `adoc plan --force` for a one-off change.

If the change alters behavior or configuration that can be documented:

- Destination: state which notes or documents must reflect it, or justify
  why none of them changes.
- Scope: with tracking, write only in your scope's `output_dir` (the manifest
  in `archeology-doc.tracking/` with the `project_id` of `archeology-doc.toml`;
  with several, the one covering the files you changed). Do not edit notes of
  other scopes: in a variant, the core's; in a component, another one's. A
  common note that applies only to some clients declares it in its frontmatter:
  `applies_to: [<scope>, …]`.
- Evidence: record the commit that introduces it (hash and change summary).
- Never approve (`adoc sync --approve`) or discard (`--discard`) a batch on the
  user's behalf: only the user decides.

### When ending a session

- Create `{{ knowledge_dir }}/memory/sessions/<YYYY-MM-DD>-<topic>.md` (temporary
  memory, template `_templates/session.md`) with what you learned.
- Only what is **verified in the code** goes into the stable memory, as an entry
  `- <YYYY-MM-DD> · <statement> · source: <path:line>`.

### Rules

- Cite every statement with `path:line`; if you cannot verify it, mark it
  `confidence: low`.
- The documented business rules are in `{{ knowledge_dir }}/features/` and
  `{{ knowledge_dir }}/modules/`.
- Never modify `openspec/specs/` directly; changes go in
  `openspec/changes/`. When you implement or archive a change, document the
  result in the vault (`openspec-docs` skill).
- Do not edit notes with `locked: true` or the content of the
  `<!-- archeology-doc:begin ... -->` regions: only archeology-doc regenerates them.
- Write the notes in English.
