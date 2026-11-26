//! `sync` con seguimiento versionado (`archeology-doc.tracking/<scope>.toml`).
//!
//! Flujo por lotes en lugar de hashes por archivo: el manifiesto fija la
//! base (`documented_commit`), cada `sync` captura `HEAD` como objetivo y
//! materializa un lote de tareas `UPD-<scope>-<hash>` agrupado por nota
//! destino. La especificación se persiste en el estado **antes** de
//! escribir los archivos, así un lote interrumpido se reanuda recreando
//! solo lo que falte. `--approve` revalida tareas cerradas, evidencia
//! (`verified_commit`/`verification`) y fuentes contra el objetivo antes
//! de avanzar `documented_commit` con `toml_edit` (formato preservado).
//! `--discard` es la salida explícita de un lote que ya no se puede aprobar.
//!
//! En una variante, lo que no difiere de la base del core es heredado: lo
//! documenta el core y no genera tareas en la variante.

use anyhow::Result;
use archeology_core::frontmatter::{self, IssueSeverity};
use archeology_core::gitcmd;
use archeology_core::index;
use archeology_core::model::{Inventory, ModuleInfo, Task, TaskStatus, TaskType};
use archeology_core::planner;
use archeology_core::state::{State, TrackingBatch, TrackingScope, TrackingTask};
use archeology_core::tracking::{self, TrackingManifest, TRACKING_DIR};
use archeology_core::validate;
use archeology_core::{t, tl, Project};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use super::sync::{refresh_agent_context, render_agent_context, AgentContext, SyncArgs};
use crate::ui;

/// Informe de seguimiento (campos aditivos; no rompe `--format json`
/// heredado porque este flujo sustituye al de hashes por completo).
#[derive(Serialize)]
struct TrackingReport {
    scope: String,
    documented_commit: String,
    target: String,
    /// `up_to_date` | `batch_created` | `would_create` | `batch_active` |
    /// `blocked` | `approved` | `discarded` | `would_discard`.
    status: &'static str,
    tasks: Vec<String>,
    /// Tareas sin cerrar; con `--discard`, las que se eliminan (o se
    /// eliminarían).
    pending: Vec<String>,
    blocked: Vec<String>,
    /// Variante: archivos del rango idénticos a la base del core (los
    /// documenta el core; no generan tareas aquí).
    inherited: usize,
    /// Componentes: archivos del rango que no son de ningún alcance (nadie
    /// los revisa; las rutas sensibles no se listan).
    unscoped: Vec<String>,
    /// `HEAD` ya va por delante del objetivo: esos commits esperan al
    /// siguiente lote (los cambios no relacionados no bloquean).
    has_newer_commits: bool,
}

/// Comprobaciones de solo lectura antes de que la resolución mutable anote
/// registro, propietario y candado (o migre configuración/estado):
/// manifiestos inválidos, alcance ambiguo o desconocido, lote huérfano
/// (manifiesto borrado, salvo con `--discard`) o alcance de otro checkout.
pub(crate) fn preflight(project: &Project, scope: Option<&str>, discard: bool) -> Result<()> {
    let manifests = tracking::load(project)?;
    let state = State::load(&project.state_file())?;
    if discard {
        let target = discard_target(&manifests, &state, scope)?;
        return check_owner(project, &state, &target);
    }
    if manifests.is_empty() {
        // Sin seguimiento, un lote huérfano no se mezcla con el flujo por
        // hashes (el lote sigue siendo la cobertura declarada).
        if let Some(orphan) = orphan_batches(&manifests, &state).first() {
            anyhow::bail!(t!(
                "cli.sync.tracking.manifest_removed",
                file = tracking::manifest_rel(orphan)
            ));
        }
        return Ok(());
    }
    let manifest = select(&manifests, scope)?;
    check_owner(project, &state, &manifest.scope)
}

/// El alcance queda atado al checkout que lo activó: el de otro checkout
/// que sigue existiendo nunca se toca desde aquí, ni siquiera para
/// descartarlo. Si la raíz anterior ya no existe (checkout movido), sigue.
fn check_owner(project: &Project, state: &State, scope: &str) -> Result<()> {
    let Some(bound) = state.tracking.get(scope) else {
        return Ok(());
    };
    if bound.root != project.root.display().to_string() && Path::new(&bound.root).is_dir() {
        anyhow::bail!(t!(
            "cli.sync.tracking.scope_conflict",
            scope = scope,
            root = bound.root
        ));
    }
    Ok(())
}

/// Alcance con el que trabaja este `sync`: el de `--scope` o el único
/// activo. Con varios componentes hay que elegir (cada uno tiene su lote y
/// su aprobación).
fn select<'a>(
    manifests: &'a [TrackingManifest],
    scope: Option<&str>,
) -> Result<&'a TrackingManifest> {
    let available = || {
        manifests
            .iter()
            .map(|m| m.scope.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    match scope {
        Some(s) => match manifests.iter().find(|m| m.scope == s) {
            Some(m) => Ok(m),
            None => anyhow::bail!(t!(
                "cli.sync.tracking.unknown_scope",
                scope = s,
                available = available()
            )),
        },
        None if manifests.len() == 1 => Ok(&manifests[0]),
        None => anyhow::bail!(t!(
            "cli.sync.tracking.scope_required",
            available = available()
        )),
    }
}

/// Alcances con lote activo y sin manifiesto activo (borrado, renombrado o
/// de otro `project.id`).
fn orphan_batches(manifests: &[TrackingManifest], state: &State) -> Vec<String> {
    state
        .tracking
        .iter()
        .filter(|(scope, entry)| {
            entry.batch.is_some() && !manifests.iter().any(|m| &m.scope == *scope)
        })
        .map(|(scope, _)| scope.clone())
        .collect()
}

/// Alcance que descarta `--discard`: el de `--scope` o el único candidato
/// (alcances activos y huérfanos con lote).
fn discard_target(
    manifests: &[TrackingManifest],
    state: &State,
    scope: Option<&str>,
) -> Result<String> {
    let mut candidates: BTreeSet<String> = manifests.iter().map(|m| m.scope.clone()).collect();
    candidates.extend(orphan_batches(manifests, state));
    let available = || candidates.iter().cloned().collect::<Vec<_>>().join(", ");
    match scope {
        Some(s) if candidates.contains(s) || state.tracking.contains_key(s) => Ok(s.to_string()),
        Some(s) => anyhow::bail!(t!(
            "cli.sync.tracking.unknown_scope",
            scope = s,
            available = available()
        )),
        None if candidates.is_empty() => anyhow::bail!(t!("cli.sync.tracking.no_batch_discard")),
        None if candidates.len() == 1 => Ok(candidates.into_iter().next().unwrap_or_default()),
        None => anyhow::bail!(t!(
            "cli.sync.tracking.scope_required",
            available = available()
        )),
    }
}

/// Lote activo de un alcance.
fn batch_of(state: &State, scope: &str) -> Option<TrackingBatch> {
    state.tracking.get(scope).and_then(|e| e.batch.clone())
}

pub fn run(project: &Project, args: SyncArgs, manifests: Vec<TrackingManifest>) -> Result<()> {
    // Combinaciones sin sentido en este modo: rechazo explícito.
    if args.approve && args.discard {
        anyhow::bail!(t!("cli.sync.tracking.approve_discard"));
    }
    if args.approve && args.dry_run {
        anyhow::bail!(t!("cli.sync.tracking.approve_dry_run"));
    }
    if args.since.is_some() {
        anyhow::bail!(t!("cli.sync.tracking.since_rejected"));
    }
    if args.no_tasks {
        anyhow::bail!(t!("cli.sync.tracking.no_tasks_rejected"));
    }

    let mut state = State::load(&project.state_file())?;

    // `--discard`: también para alcances huérfanos (sin manifiesto activo).
    if args.discard {
        let scope = discard_target(&manifests, &state, args.scope.as_deref())?;
        check_owner(project, &state, &scope)?;
        let ctx = refresh_agent_context(project, args.dry_run)?;
        let report = discard(project, &mut state, &scope, args.dry_run)?;
        print_report(project, &args, &report, &ctx);
        return Ok(());
    }

    let manifest = select(&manifests, args.scope.as_deref())?.clone();
    check_owner(project, &state, &manifest.scope)?;
    // Lotes huérfanos de otros alcances: aviso; no bloquean este.
    for orphan in orphan_batches(&manifests, &state) {
        eprintln!(
            "{}",
            t!(
                "cli.sync.tracking.orphan_batch",
                scope = orphan,
                file = tracking::manifest_rel(&orphan)
            )
        );
    }
    // Checkout movido (la raíz anterior ya no existe): el alcance sigue
    // siendo el mismo, solo cambia dónde está.
    if let Some(bound) = state.tracking.get_mut(&manifest.scope) {
        bound.root = project.root.display().to_string();
    }

    // Un lote persistido se reutiliza solo con el mismo manifiesto; si el
    // único cambio es `documented_commit` ya en el objetivo, es un cierre
    // interrumpido que `--approve` reconcilia.
    let active = batch_of(&state, &manifest.scope);
    if let Some(batch) = &active {
        let advanced = manifest.same_except_commit(&batch.manifest)
            && manifest.documented_commit == batch.target;
        if batch.manifest != manifest && !advanced {
            anyhow::bail!(t!(
                "core.tracking.manifest_changed",
                file = tracking::manifest_rel(&manifest.scope)
            ));
        }
    }

    // Región `context` de AGENTS.md antes de persistir el lote o aprobar:
    // si la región está dañada o es un symlink, nada se guarda.
    let ctx = refresh_agent_context(project, args.dry_run)?;

    let report = if args.approve {
        approve(project, &mut state, &manifest)?
    } else {
        match active {
            Some(batch) => reuse(project, &mut state, &manifest, &batch, args.dry_run)?,
            None => create(project, &mut state, &manifest, &manifests, args.dry_run)?,
        }
    };

    print_report(project, &args, &report, &ctx);
    Ok(())
}

/// Descarta el lote activo de `scope`: elimina sus tareas sin cerrar y
/// libera el alcance. No toca el manifiesto ni las notas; las tareas
/// cerradas se conservan como historial. El siguiente `sync` crea un lote
/// nuevo desde la misma base.
fn discard(project: &Project, state: &mut State, scope: &str, dry: bool) -> Result<TrackingReport> {
    let Some(entry) = state.tracking.get(scope) else {
        anyhow::bail!(t!("cli.sync.tracking.no_batch_discard"));
    };
    let batch = entry.batch.clone();
    let scope = scope.to_string();
    let mut removed = Vec::new();
    for t in batch.iter().flat_map(|b| &b.tasks) {
        let path = project.tasks_dir().join(format!("{}.md", t.task_id));
        let done = fs::read_to_string(&path)
            .ok()
            .and_then(|text| planner::parse_task(&text))
            .is_some_and(|m| m.status == "done");
        if done {
            continue;
        }
        removed.push(t.task_id.clone());
        if !dry {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            state.tasks.remove(&t.task_id);
        }
    }
    if !dry {
        state.tracking.remove(&scope);
        state.save(&project.state_file())?;
    }
    Ok(TrackingReport {
        scope,
        documented_commit: batch
            .as_ref()
            .map(|b| b.manifest.documented_commit.clone())
            .unwrap_or_default(),
        target: batch.as_ref().map(|b| b.target.clone()).unwrap_or_default(),
        status: if dry { "would_discard" } else { "discarded" },
        tasks: batch
            .iter()
            .flat_map(|b| &b.tasks)
            .map(|t| t.task_id.clone())
            .collect(),
        pending: removed,
        blocked: vec![],
        inherited: 0,
        unscoped: vec![],
        has_newer_commits: false,
    })
}

/// Lote activo: mismo objetivo aunque `HEAD` haya avanzado; recrea solo
/// los archivos de tarea que falten (especificación persistida, archivos
/// no) y nunca sobrescribe una tarea en curso.
fn reuse(
    project: &Project,
    state: &mut State,
    manifest: &TrackingManifest,
    batch: &TrackingBatch,
    dry: bool,
) -> Result<TrackingReport> {
    if !dry {
        let mut recreated = false;
        for t in &batch.tasks {
            let path = project.tasks_dir().join(format!("{}.md", t.task_id));
            if !path.is_file() {
                materialize(project, batch, t)?;
                state.tasks.insert(t.task_id.clone(), "pending".to_string());
                recreated = true;
            }
        }
        if recreated {
            state.save(&project.state_file())?;
        }
    }
    Ok(TrackingReport {
        scope: manifest.scope.clone(),
        documented_commit: manifest.documented_commit.clone(),
        target: batch.target.clone(),
        status: "batch_active",
        tasks: batch.tasks.iter().map(|t| t.task_id.clone()).collect(),
        pending: pending_tasks(project, batch),
        blocked: vec![],
        inherited: 0,
        unscoped: vec![],
        has_newer_commits: gitcmd::resolve_commit(&project.root, "HEAD")
            .map(|h| h != batch.target)
            .unwrap_or(false),
    })
}

/// Sin lote: resuelve base/objetivo, exige linearidad, clasifica el diff y
/// agrupa por nota destino. Si hay bloqueos se informa sin persistir nada
/// (no se declara cobertura). `manifests` son todos los alcances activos
/// (componentes): lo que no es de ninguno se informa.
fn create(
    project: &Project,
    state: &mut State,
    manifest: &TrackingManifest,
    manifests: &[TrackingManifest],
    dry: bool,
) -> Result<TrackingReport> {
    let file = tracking::manifest_rel(&manifest.scope);
    let Some(base) = gitcmd::resolve_commit(&project.root, &manifest.documented_commit) else {
        anyhow::bail!(t!(
            "cli.sync.tracking.base_unresolved",
            rev = manifest.documented_commit,
            file = file
        ));
    };
    let Some(target) = gitcmd::resolve_commit(&project.root, "HEAD") else {
        anyhow::bail!(t!("cli.sync.tracking.no_head"));
    };
    if base == target {
        return Ok(TrackingReport {
            scope: manifest.scope.clone(),
            documented_commit: manifest.documented_commit.clone(),
            target,
            status: "up_to_date",
            tasks: vec![],
            pending: vec![],
            blocked: vec![],
            inherited: 0,
            unscoped: vec![],
            has_newer_commits: false,
        });
    }
    if gitcmd::is_ancestor(&project.root, &base, &target) != Some(true) {
        anyhow::bail!(t!(
            "cli.sync.tracking.diverged",
            base = manifest.documented_commit,
            file = file
        ));
    }
    let Some(changes) = diff_between(&project.root, &base, &target) else {
        anyhow::bail!(t!(
            "cli.sync.tracking.git_failed",
            base = base,
            target = target
        ));
    };

    // Variante: archivos en los que no difiere de la base del core. Son
    // heredados: los documenta el core, la variante solo su diferencia.
    let core_delta: Option<BTreeSet<String>> = match tracking::core_baseline(project, manifest)? {
        Some(rev) => {
            let Some(core) = gitcmd::resolve_commit(&project.root, &rev) else {
                anyhow::bail!(t!(
                    "cli.sync.tracking.core_unresolved",
                    rev = rev,
                    file = file
                ));
            };
            let Some(delta) = diff_between(&project.root, &core, &target) else {
                anyhow::bail!(t!(
                    "cli.sync.tracking.git_failed",
                    base = core,
                    target = target
                ));
            };
            Some(delta.into_iter().collect())
        }
        None => None,
    };

    // Notas propias del alcance que citan cada fuente (el principal no
    // cuenta las de los componentes anidados en su subárbol).
    let out_dir = archeology_core::config::normalize_inner_path(&manifest.output_dir)
        .unwrap_or_else(|| manifest.output_dir.clone());
    state.source_to_notes = index::source_index(project);
    let cited_here = |path: &str| {
        state
            .source_to_notes
            .get(&index::normalize_rel_path(path))
            .is_some_and(|notes| notes.iter().any(|n| manifest.owns_note(manifests, n)))
    };

    // Salidas propias, metadatos y proyectos anidados no generan tareas
    // (evitan ciclos); secretos bloquean sin exponer la ruta en la salida.
    // Un componente revisa sus `paths` y lo que citan sus notas (un cambio
    // de API llega también al componente que la consume).
    let mut secrets = 0usize;
    let mut inherited = 0usize;
    let mut unscoped = Vec::new();
    let mut unverifiable: Vec<String> = Vec::new();
    let mut files = Vec::new();
    for path in changes {
        if is_doc_output(project, &path) || project.in_nested_project(&path) {
            continue;
        }
        if core_delta.as_ref().is_some_and(|d| !d.contains(&path)) {
            inherited += 1;
            continue;
        }
        let secret =
            frontmatter::looks_like_secret_path(&path, &project.config.scan.secrets_patterns);
        if !manifest.covers(manifests, &path) && !cited_here(&path) {
            if !secret && !manifests.iter().any(|m| m.covers(manifests, &path)) {
                unscoped.push(path);
            }
            continue;
        }
        if secret {
            secrets += 1;
            continue;
        }
        // Lo que `--approve` no podría comparar con el objetivo bloquea ya
        // aquí, en vez de dejar un lote que nunca se aprobaría.
        if matches!(
            target_entry(&project.root, &target, &path),
            TargetEntry::Other | TargetEntry::Error
        ) {
            unverifiable.push(format!("unverifiable:{path}"));
            continue;
        }
        files.push(path);
    }

    // Destinos: notas del subárbol del alcance que ya citan la fuente; una
    // nota bloqueada afectada exige resolución explícita (bloquea el lote).
    let mut dest_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut blocked: Vec<String> = Vec::new();
    let mut uncovered: Vec<String> = Vec::new();
    for path in files {
        let citing: Vec<String> = state
            .source_to_notes
            .get(&index::normalize_rel_path(&path))
            .map(|notes| {
                notes
                    .iter()
                    .filter(|n| manifest.owns_note(manifests, n))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut covered = false;
        let mut blocked_cited = false;
        for note in citing {
            if let Some(b) = dest_blocked(project, &note) {
                blocked.push(b);
                blocked_cited = true;
            } else {
                dest_map.entry(note).or_default().push(path.clone());
                covered = true;
            }
        }
        // Solo citada por notas bloqueadas → bloqueo ya informado, sin
        // destino (no declara cobertura); sin citas → nota de módulo.
        if !covered && !blocked_cited {
            uncovered.push(path);
        }
    }

    // Sin cita dentro del alcance → nota de módulo en el subárbol destino
    // (`<output_dir>/modules/<módulo|directorio>.md`). El nombre se sanea
    // (slug) para que nunca pueda escapar de `output_dir`, y un destino
    // con symlink en su ruta bloquea en vez de declarar cobertura.
    if !uncovered.is_empty() {
        let inv: Option<Inventory> = fs::read_to_string(project.inventory_file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for f in uncovered {
            let name = inv
                .as_ref()
                .and_then(|i| module_of(i, &f))
                .map(|m| slug(&m.name))
                .unwrap_or_else(|| {
                    let dir = f.rsplit_once('/').map(|(d, _)| d).unwrap_or(".");
                    if dir == "." || dir.is_empty() {
                        "root".to_string()
                    } else {
                        slug(dir)
                    }
                });
            groups.entry(name).or_default().push(f);
        }
        for (name, group) in groups {
            let dest = format!("{out_dir}/modules/{name}.md");
            if let Some(b) = dest_blocked(project, &dest) {
                blocked.push(b);
                continue;
            }
            dest_map.entry(dest).or_default().extend(group);
        }
    }

    let mut blocked_labels: Vec<String> = Vec::new();
    if secrets > 0 {
        blocked_labels.push(format!("secret:{secrets}"));
    }
    blocked_labels.extend(unverifiable);
    blocked_labels.extend(blocked);

    if !blocked_labels.is_empty() {
        return Ok(TrackingReport {
            scope: manifest.scope.clone(),
            documented_commit: manifest.documented_commit.clone(),
            target,
            status: "blocked",
            tasks: vec![],
            pending: vec![],
            blocked: blocked_labels,
            inherited,
            unscoped,
            has_newer_commits: false,
        });
    }
    if dest_map.is_empty() {
        // Solo cambios documentales, metadatos o heredados: nada que revisar.
        return Ok(TrackingReport {
            scope: manifest.scope.clone(),
            documented_commit: manifest.documented_commit.clone(),
            target,
            status: "up_to_date",
            tasks: vec![],
            pending: vec![],
            blocked: vec![],
            inherited,
            unscoped,
            has_newer_commits: false,
        });
    }

    // Una tarea por destino; el id es determinista de objetivo + destino.
    let tasks: Vec<TrackingTask> = dest_map
        .into_iter()
        .map(|(produce, mut read)| {
            read.sort();
            read.dedup();
            TrackingTask {
                task_id: planner::tracking_task_id(&manifest.scope, &target, &produce),
                produce,
                read,
            }
        })
        .collect();

    let batch = TrackingBatch {
        manifest: manifest.clone(),
        target: target.clone(),
        tasks,
    };
    if !dry {
        // Especificación persistida ANTES de materializar archivos; el
        // alcance se reserva en la misma primera escritura del lote.
        state.tracking.insert(
            manifest.scope.clone(),
            TrackingScope {
                project_id: manifest.project_id.clone(),
                root: project.root.display().to_string(),
                batch: Some(batch.clone()),
            },
        );
        for t in &batch.tasks {
            state.tasks.insert(t.task_id.clone(), "pending".to_string());
        }
        state.save(&project.state_file())?;
        for t in &batch.tasks {
            materialize(project, &batch, t)?;
        }
    }
    Ok(TrackingReport {
        scope: manifest.scope.clone(),
        documented_commit: manifest.documented_commit.clone(),
        target,
        status: if dry { "would_create" } else { "batch_created" },
        tasks: batch.tasks.iter().map(|t| t.task_id.clone()).collect(),
        pending: batch.tasks.iter().map(|t| t.task_id.clone()).collect(),
        blocked: vec![],
        inherited,
        unscoped,
        has_newer_commits: false,
    })
}

/// Aprueba el lote: todas las tareas cerradas con evidencia válida para el
/// objetivo y fuentes intactas. `done --force` no prueba nada: la
/// evidencia se revalida aquí igual que la salida, y solo cuenta el
/// destino esperado del lote — nada de lo editable en la tarea se cree.
fn approve(
    project: &Project,
    state: &mut State,
    manifest: &TrackingManifest,
) -> Result<TrackingReport> {
    let Some(batch) = batch_of(state, &manifest.scope) else {
        anyhow::bail!(t!("cli.sync.tracking.no_batch"));
    };

    let mut pending: Vec<String> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    let mut dirty: Vec<String> = Vec::new();

    // El objetivo debe seguir siendo ancestro de HEAD: si el historial
    // retrocedió, la revisión hecha contra él ya no vale.
    let target_ok = gitcmd::resolve_commit(&project.root, "HEAD")
        .map(|h| gitcmd::is_ancestor(&project.root, &batch.target, &h) == Some(true))
        .unwrap_or(false);
    if !target_ok {
        problems.push(t!(
            "cli.sync.tracking.target_not_ancestor",
            target = short(&batch.target)
        ));
    }

    for t in &batch.tasks {
        // Destino verificable: archivo regular dentro del proyecto, sin
        // symlinks en ningún componente y sin `locked` en la nota.
        if archeology_core::fsutil::check_no_symlinks(&project.root, &project.root.join(&t.produce))
            .is_err()
        {
            problems.push(t!("cli.sync.tracking.unsafe_dest", task = t.task_id));
            continue;
        }
        if note_locked(project, &t.produce) {
            problems.push(t!("cli.sync.tracking.locked_dest", task = t.task_id));
            continue;
        }

        let path = project.tasks_dir().join(format!("{}.md", t.task_id));
        let Ok(text) = fs::read_to_string(&path) else {
            pending.push(t.task_id.clone());
            continue;
        };
        let Some(meta) = planner::parse_task(&text) else {
            problems.push(t!("cli.sync.tracking.bad_task", task = t.task_id));
            continue;
        };
        if meta.task_id != t.task_id {
            problems.push(t!("cli.sync.tracking.bad_task_id", task = t.task_id));
        }
        if meta.verified_commit_target.as_deref() != Some(batch.target.as_str()) {
            problems.push(t!("cli.sync.tracking.bad_target", task = t.task_id));
        }
        // El destino del lote es contractual: exacto y nunca opcional.
        if meta.produce != vec![t.produce.clone()] || meta.optional.contains(&t.produce) {
            problems.push(t!("cli.sync.tracking.bad_produce", task = t.task_id));
        }
        if meta.status != "done" {
            pending.push(t.task_id.clone());
            continue;
        }
        // Salida del destino esperado (no el `produce` editable) con
        // evidencia del objetivo. Misma severidad que `task done`: los
        // errores bloquean; los avisos se muestran.
        let check = validate::check_task_output(
            project,
            &[t.produce.clone()],
            &[],
            None,
            Some(&batch.target),
        );
        for i in &check.issues {
            let item = format!("{}: {}: {}", t.task_id, i.path, i.message);
            if i.severity == IssueSeverity::Error {
                problems.push(item);
            } else {
                eprintln!("{}", t!("cli.sync.tracking.warning_item", item = item));
            }
        }
        // Fuentes contra el objetivo (índice + árbol real, sin filtros).
        for src in &t.read {
            if !source_matches_target(&project.root, src, &batch.target) {
                dirty.push(src.clone());
            }
        }
    }
    dirty.sort();
    dirty.dedup();

    if !pending.is_empty() || !problems.is_empty() || !dirty.is_empty() {
        for id in &pending {
            eprintln!("{}", t!("cli.sync.tracking.pending_item", id = id));
        }
        for p in &problems {
            eprintln!("{p}");
        }
        for f in &dirty {
            eprintln!("{}", t!("cli.sync.tracking.dirty_item", file = f));
        }
        if !dirty.is_empty() {
            eprintln!("{}", t!("cli.sync.tracking.dirty_hint"));
        }
        anyhow::bail!(t!(
            "cli.sync.tracking.approve_rejected",
            pending = pending.len(),
            problems = problems.len(),
            dirty = dirty.len()
        ));
    }

    // Cierre interrumpido: si el manifiesto ya apunta al objetivo no se
    // reescribe; solo se limpia el lote.
    if manifest.documented_commit != batch.target {
        tracking::advance_documented_commit(project, &batch.manifest, &batch.target)?;
    }
    if let Some(entry) = state.tracking.get_mut(&manifest.scope) {
        entry.batch = None;
    }
    // `knowledge_commit` describe todo el vault: un componente solo
    // documenta su parte.
    if manifest.paths.is_empty() {
        state.knowledge_commit = Some(batch.target.clone());
    }
    state.save(&project.state_file())?;

    Ok(TrackingReport {
        scope: manifest.scope.clone(),
        documented_commit: batch.target.clone(),
        target: batch.target.clone(),
        status: "approved",
        tasks: batch.tasks.iter().map(|t| t.task_id.clone()).collect(),
        pending: vec![],
        blocked: vec![],
        inherited: 0,
        unscoped: vec![],
        has_newer_commits: gitcmd::resolve_commit(&project.root, "HEAD")
            .map(|h| h != batch.target)
            .unwrap_or(false),
    })
}

/// Materializa la tarea del lote; idempotente (no sobrescribe).
fn materialize(project: &Project, batch: &TrackingBatch, t: &TrackingTask) -> Result<()> {
    let path = project.tasks_dir().join(format!("{}.md", t.task_id));
    if path.is_file() {
        return Ok(());
    }
    let rules = planner::TaskRules::from_config(&project.config);
    let task = Task {
        task_id: t.task_id.clone(),
        kind: TaskType::Module,
        module: t
            .produce
            .trim_end_matches(".md")
            .rsplit('/')
            .next()
            .map(String::from),
        status: TaskStatus::Pending,
        depends_on: vec![],
        read: t.read.clone(),
        produce: vec![t.produce.clone()],
        objective: tl!(
            rules.lang,
            "doc.plan.tracking_objective",
            dest = t.produce,
            target = short(&batch.target)
        ),
    };
    fs::create_dir_all(project.tasks_dir())?;
    archeology_core::fsutil::atomic_write(
        &path,
        planner::tracking_task_markdown(&task, &batch.target, &rules).as_bytes(),
    )?;
    Ok(())
}

/// Lo que el objetivo guarda para la ruta: ausente, archivo, symlink,
/// submódulo u otro tipo que no sabemos comparar.
enum TargetEntry {
    Absent,
    Blob(String),
    /// `120000`: el contenido del objeto es el destino del enlace.
    Symlink(String),
    /// `160000`: commit del submódulo.
    Gitlink(String),
    Other,
    /// git falló o la salida no es UTF-8: se bloquea, no se adivina.
    Error,
}

/// `git --literal-pathspecs ls-tree -z TARGET -- REL`: entradas
/// `<mode> <type> <oid>\t<path>` separadas por NUL.
fn target_entry(root: &Path, target: &str, rel: &str) -> TargetEntry {
    let Ok(out) = gitcmd::git_command(root)
        .args(["--literal-pathspecs", "ls-tree", "-z", target, "--", rel])
        .output()
    else {
        return TargetEntry::Error;
    };
    if !out.status.success() {
        return TargetEntry::Error;
    }
    let Ok(text) = std::str::from_utf8(&out.stdout) else {
        return TargetEntry::Error;
    };
    for entry in text.split('\0').filter(|e| !e.is_empty()) {
        let Some((meta, path)) = entry.split_once('\t') else {
            return TargetEntry::Error;
        };
        if path != rel {
            continue;
        }
        let mut it = meta.split_whitespace();
        match (it.next(), it.next(), it.next()) {
            (Some(mode), Some("blob"), Some(oid)) if matches!(mode, "100644" | "100755") => {
                return TargetEntry::Blob(oid.to_string());
            }
            (Some("120000"), Some("blob"), Some(oid)) => {
                return TargetEntry::Symlink(oid.to_string());
            }
            (Some("160000"), Some("commit"), Some(oid)) => {
                return TargetEntry::Gitlink(oid.to_string());
            }
            (Some(_), Some(_), Some(_)) => return TargetEntry::Other,
            _ => return TargetEntry::Error,
        }
    }
    TargetEntry::Absent
}

/// ¿Sigue la fuente exactamente como en el objetivo? Tres comprobaciones:
/// árbol del objetivo (`ls-tree`), índice (`diff --cached`) y árbol de
/// trabajo, sin ejecutar filtros del repositorio:
///
/// - Archivo: OID del contenido (`hash-object --no-filters`); una diferencia
///   solo de fin de línea (CRLF con `core.autocrlf` o `eol=crlf`, LF en el
///   objeto) no es un cambio.
/// - Symlink: OID del destino del enlace (o del archivo con el destino como
///   texto si el sistema no tiene symlinks, `core.symlinks=false`).
/// - Submódulo: el commit del índice y, si está inicializado, su `HEAD`.
///
/// Una borrada en el objetivo debe seguir ausente aunque reaparezca sin
/// seguimiento; lo que no se puede verificar bloquea (devuelve false).
fn source_matches_target(root: &Path, rel: &str, target: &str) -> bool {
    let abs = root.join(rel);
    match target_entry(root, target, rel) {
        TargetEntry::Absent => {
            matches!(fs::symlink_metadata(&abs), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        }
        TargetEntry::Blob(oid) => {
            // Solo archivos regulares: symlink o directorio no se verifican.
            match fs::symlink_metadata(&abs) {
                Ok(m) if m.is_file() => {}
                _ => return false,
            }
            if !index_matches(root, rel, target) {
                return false;
            }
            let Ok(bytes) = fs::read(&abs) else {
                return false;
            };
            if hash_blob(root, &bytes).as_deref() == Some(oid.as_str()) {
                return true;
            }
            // Fin de línea: se normaliza aquí (CRLF → LF), sin filtros.
            bytes.windows(2).any(|w| w == b"\r\n")
                && hash_blob(root, &crlf_to_lf(&bytes)).as_deref() == Some(oid.as_str())
        }
        TargetEntry::Symlink(oid) => {
            let bytes = match fs::symlink_metadata(&abs) {
                Ok(m) if m.file_type().is_symlink() => {
                    fs::read_link(&abs).ok().map(|t| link_bytes(&t))
                }
                Ok(m) if m.is_file() => fs::read(&abs).ok(),
                _ => None,
            };
            index_matches(root, rel, target)
                && bytes.is_some_and(|b| hash_blob(root, &b).as_deref() == Some(oid.as_str()))
        }
        TargetEntry::Gitlink(oid) => {
            // Sin inicializar (sin `.git`) no hay checkout que pueda diferir.
            index_matches(root, rel, target)
                && (!abs.join(".git").exists()
                    || gitcmd::resolve_commit(&abs, "HEAD").as_deref() == Some(oid.as_str()))
        }
        TargetEntry::Other | TargetEntry::Error => false,
    }
}

/// El índice no declara cambios en `rel` frente al objetivo.
fn index_matches(root: &Path, rel: &str, target: &str) -> bool {
    gitcmd::git_command(root)
        .args([
            "--literal-pathspecs",
            "diff",
            "--cached",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--quiet",
            target,
            "--",
            rel,
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Destino de un symlink tal como lo guarda git (bytes, con `/`).
#[cfg(unix)]
fn link_bytes(target: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    target.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn link_bytes(target: &Path) -> Vec<u8> {
    target.to_string_lossy().replace('\\', "/").into_bytes()
}

/// OID del objeto que tendría `bytes` en el repositorio (SHA-1 o SHA-256
/// según el repo): `git hash-object --no-filters --stdin`.
fn hash_blob(root: &Path, bytes: &[u8]) -> Option<String> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = gitcmd::git_command(root)
        .args(["hash-object", "--no-filters", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // El pipe se cierra al soltar `stdin` (fin de la entrada).
    let written = child
        .stdin
        .take()
        .map(|mut stdin| stdin.write_all(bytes).is_ok())
        .unwrap_or(false);
    let out = child.wait_with_output().ok()?;
    (written && out.status.success())
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `\r\n` → `\n` (un `\r` suelto se conserva).
fn crlf_to_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            continue;
        }
        out.push(b);
    }
    out
}

/// `git diff BASE TARGET` con la salida `-z` (rutas sin escapar). Rutas
/// relativas a la raíz del proyecto (`--relative`), que puede ser un
/// subdirectorio del repositorio. UTF-8 estricto: una ruta que no se puede
/// representar bloquea el lote.
fn diff_between(root: &Path, base: &str, target: &str) -> Option<Vec<String>> {
    let out = gitcmd::git_command(root)
        .args([
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--name-status",
            "--relative",
            "-z",
            base,
            target,
            "--",
            ".",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&out.stdout).ok()?;
    let mut parts = text.split('\0').filter(|s| !s.is_empty());
    let mut files = Vec::new();
    while let (Some(_status), Some(path)) = (parts.next(), parts.next()) {
        files.push(path.to_string());
    }
    Some(files)
}

/// Salidas propias y metadatos: excluirlas evita ciclos de documentación
/// que se documenta a sí misma.
fn is_doc_output(project: &Project, rel: &str) -> bool {
    let under = |dir: &str| {
        let dir = dir.trim_matches('/');
        !dir.is_empty() && (rel == dir || rel.starts_with(&format!("{dir}/")))
    };
    under(&project.config.paths.knowledge)
        || under(&project.config.paths.docs)
        || rel == "AGENTS.md"
        || rel == "CLAUDE.md"
        || rel == "llms.txt"
        || rel.starts_with(&format!("{TRACKING_DIR}/"))
        || rel == ".cursor/rules/archeology-doc.mdc"
        || rel == ".cursor/rules/arqueology-doc.mdc"
        || rel.starts_with(".agents/")
        || rel == ".github/copilot-instructions.md"
        || rel.starts_with(".archeology-doc/")
        || rel.starts_with(".arqueology-doc/")
}

/// Bloqueo de un destino: `locked:` si la nota está bloqueada, `unsafe:`
/// si su ruta tiene symlinks o escapa del proyecto (sin cobertura).
fn dest_blocked(project: &Project, rel: &str) -> Option<String> {
    if note_locked(project, rel) {
        return Some(format!("locked:{rel}"));
    }
    if archeology_core::fsutil::check_no_symlinks(&project.root, &project.root.join(rel)).is_err() {
        return Some(format!("unsafe:{rel}"));
    }
    None
}

/// `locked` en el frontmatter de la nota destino (o `status: locked`).
fn note_locked(project: &Project, rel: &str) -> bool {
    let Ok(text) = fs::read_to_string(project.root.join(rel)) else {
        return false;
    };
    frontmatter::NoteFrontmatter::parse(&text)
        .map(|fm| fm.locked || fm.status.as_deref() == Some("locked"))
        .unwrap_or(false)
}

/// Módulo del inventario al que pertenece la ruta (prefijo más largo;
/// misma semántica que `planner::in_module`).
fn module_of<'a>(inv: &'a Inventory, rel: &str) -> Option<&'a ModuleInfo> {
    inv.modules
        .iter()
        .filter(|m| {
            if m.path == "." {
                !rel.contains('/')
            } else {
                match rel.strip_prefix(&format!("{}/", m.path)) {
                    Some(rest) => m.recursive || !rest.contains('/'),
                    None => false,
                }
            }
        })
        .max_by_key(|m| m.path.len())
}

/// Tareas del lote cuyo archivo no existe o no está `done`.
fn pending_tasks(project: &Project, batch: &TrackingBatch) -> Vec<String> {
    batch
        .tasks
        .iter()
        .filter(|t| {
            let path = project.tasks_dir().join(format!("{}.md", t.task_id));
            let Ok(text) = fs::read_to_string(&path) else {
                return true;
            };
            planner::parse_task(&text)
                .map(|m| m.status != "done")
                .unwrap_or(true)
        })
        .map(|t| t.task_id.clone())
        .collect()
}

fn slug(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn short(oid: &str) -> String {
    oid.chars().take(7).collect()
}

const LABEL_WIDTH: usize = 22;

fn row(out: &mut String, label: &str, value: &str) {
    out.push_str(&format!(
        "{} {value}\n",
        ui::bold(&ui::pad(label, LABEL_WIDTH))
    ));
}

/// Etiqueta segura de bloqueo → texto localizado (sin filtrar rutas
/// sensibles).
fn blocked_label(label: &str) -> String {
    if let Some(count) = label.strip_prefix("secret:") {
        t!("cli.sync.tracking.blocked_secret", count = count)
    } else if let Some(note) = label.strip_prefix("locked:") {
        t!("cli.sync.tracking.blocked_locked", note = note)
    } else if let Some(note) = label.strip_prefix("unsafe:") {
        t!("cli.sync.tracking.blocked_unsafe", note = note)
    } else if let Some(path) = label.strip_prefix("unverifiable:") {
        t!("cli.sync.tracking.blocked_unverifiable", path = path)
    } else {
        label.to_string()
    }
}

fn print_report(project: &Project, args: &SyncArgs, report: &TrackingReport, ctx: &AgentContext) {
    if args.format == "json" {
        #[derive(Serialize)]
        struct Out<'a> {
            dry_run: bool,
            agents_md: &'a str,
            context_completed: &'a [String],
            tracking: &'a TrackingReport,
        }
        if let Ok(json) = serde_json::to_string_pretty(&Out {
            dry_run: args.dry_run,
            agents_md: ctx.agents_md,
            context_completed: &ctx.completed,
            tracking: report,
        }) {
            println!("{json}");
        }
        return;
    }

    let mut out = format!(
        "{} {}\n\n",
        ui::bold("adoc sync"),
        ui::dim(&format!("· {}", project.config.project.name))
    );
    if args.dry_run {
        out.push_str(&ui::yellow(&t!("cli.sync.dry_run_banner")));
        out.push('\n');
    }
    row(&mut out, &t!("cli.sync.label.tracking"), &report.scope);
    row(
        &mut out,
        &t!("cli.sync.label.tracking_base"),
        &short(&report.documented_commit),
    );
    row(
        &mut out,
        &t!("cli.sync.label.tracking_target"),
        &short(&report.target),
    );
    out.push('\n');
    match report.status {
        "up_to_date" => {
            out.push_str(&ui::green(&t!("cli.sync.tracking.up_to_date")));
            out.push('\n');
        }
        "blocked" => {
            for b in &report.blocked {
                out.push_str(&format!("  {} {}\n", ui::yellow("!"), blocked_label(b)));
            }
        }
        "approved" => {
            out.push_str(&ui::green(&t!(
                "cli.sync.tracking.approved",
                commit = short(&report.target)
            )));
            out.push('\n');
        }
        "discarded" | "would_discard" => {
            let key = if report.status == "discarded" {
                "cli.sync.tracking.discarded"
            } else {
                "cli.sync.tracking.would_discard"
            };
            out.push_str(&format!("  {}\n", t!(key, count = report.pending.len())));
            for id in &report.pending {
                out.push_str(&format!("    {}\n", ui::dim(id)));
            }
        }
        _ => {
            let key = match report.status {
                "would_create" => "cli.sync.tracking.would_create",
                "batch_created" => "cli.sync.tracking.batch_created",
                _ => "cli.sync.tracking.batch",
            };
            out.push_str(&format!(
                "  {}\n",
                t!(
                    key,
                    tasks = report.tasks.len(),
                    pending = report.pending.len()
                )
            ));
            for id in &report.pending {
                out.push_str(&format!("    {id} {}\n", ui::dim("· pending")));
            }
        }
    }
    if report.inherited > 0 {
        out.push_str(&format!(
            "  {}\n",
            ui::dim(&t!("cli.sync.tracking.inherited", count = report.inherited))
        ));
    }
    if !report.unscoped.is_empty() {
        out.push_str(&format!(
            "  {} {}\n",
            ui::yellow("!"),
            t!("cli.sync.tracking.unscoped", count = report.unscoped.len())
        ));
        for path in &report.unscoped {
            out.push_str(&format!("    {}\n", ui::dim(path)));
        }
    }
    if report.has_newer_commits {
        out.push_str(&format!("  {}\n", ui::dim(&t!("cli.sync.tracking.newer"))));
    }
    out.push_str(&render_agent_context(
        ctx.agents_md,
        &ctx.completed,
        args.dry_run,
        LABEL_WIDTH,
    ));
    let next = if report.status == "blocked" {
        Some(t!("cli.sync.next.tracking_blocked"))
    } else if report.status == "discarded" {
        Some(t!("cli.sync.next.tracking_new_batch"))
    } else if report.status == "would_discard" {
        None
    } else if !report.pending.is_empty() {
        Some(t!("cli.sync.next.tracking_run"))
    } else if report.status == "batch_active" {
        Some(t!("cli.sync.next.tracking_approve"))
    } else {
        None
    };
    match next {
        Some(step) => out.push_str(&format!(
            "{} {}\n",
            ui::bold(&ui::pad(&t!("cli.sync.label.next"), LABEL_WIDTH)),
            ui::dim(&step)
        )),
        None => out.push_str(&format!(
            "{} {}\n",
            ui::bold(&ui::pad(&t!("cli.sync.label.next"), LABEL_WIDTH)),
            ui::dim(&t!("cli.sync.next.nothing"))
        )),
    }
    if args.dry_run {
        out.push_str(&ui::dim(&t!("cli.sync.dry_run")));
        out.push('\n');
    }
    print!("{out}");
}

#[cfg(test)]
mod tests {
    use super::crlf_to_lf;

    #[test]
    fn crlf_to_lf_keeps_lone_carriage_returns() {
        assert_eq!(crlf_to_lf(b"a\r\nb\rc\r\n"), b"a\nb\rc\n".to_vec());
        assert_eq!(crlf_to_lf(b"\r"), b"\r".to_vec());
        assert_eq!(crlf_to_lf(b""), Vec::<u8>::new());
    }
}
