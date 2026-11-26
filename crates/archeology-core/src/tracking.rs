//! Seguimiento versionado optativo: manifiestos `archeology-doc.tracking/<scope>.toml`.
//!
//! Un checkout con un manifiesto propio activa el flujo por lotes de
//! `adoc sync`: `documented_commit` marca qué commit de git ya está
//! documentado; `sync` propone un lote desde ese punto hasta el `HEAD`
//! capturado y, solo cuando el usuario aprueba el lote, avanza
//! `documented_commit` al objetivo.
//!
//! Hay un archivo por alcance (`scope`). Activos en un checkout son los que
//! tienen su `[project].id`:
//!
//! - Uno solo (`core.toml`): todo el proyecto, un lote y una aprobación.
//! - Varios, por componente (`backend.toml`, `frontend.toml`): cada uno
//!   declara sus `paths` (disjuntas) y su `output_dir`, con su propio lote y
//!   su propia aprobación (`adoc sync --scope <alcance>`).
//!
//! Una variante (p. ej. la rama de un cliente) declara `variant_of` y usa un
//! `[project].id` distinto (alta: `adoc init --new-id` en el checkout de la
//! variante, nunca en el del core). Con un archivo por alcance, el merge del
//! core a una variante no choca: cada uno solo escribe el suyo, y la variante
//! recibe el manifiesto del core con el merge (de ahí sale la base con la que
//! se compara). `output_dir` es el subárbol de `paths.knowledge` que el
//! alcance documenta; las notas fuera de él no las toca.

use crate::error::{Error, Result};
use crate::project::Project;
use crate::t;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Directorio versionable con un manifiesto por alcance, en la raíz del checkout.
pub const TRACKING_DIR: &str = "archeology-doc.tracking";

/// Alcance reservado para el proyecto principal (las variantes usan slugs).
pub const CORE_SCOPE: &str = "core";

/// Manifiesto de seguimiento versionado (`archeology-doc.tracking/<scope>.toml`).
///
/// También es el snapshot que se guarda en el lote: al aprobarlo se comparan
/// todos los campos con el manifiesto actual antes de tocarlo, porque una
/// base distinta o un `output_dir` movido invalidan la revisión hecha.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackingManifest {
    /// Slug estable del alcance (`core` reservado para el core). Igual al
    /// nombre del archivo.
    pub scope: String,
    /// `[project].id` del checkout que documenta este alcance.
    pub project_id: String,
    /// OID explícito del último commit documentado (la base del lote).
    pub documented_commit: String,
    /// Subárbol de `paths.knowledge` que documenta este alcance.
    pub output_dir: String,
    /// Componente: rutas del código que revisa (directorios o archivos
    /// relativos a la raíz). Vacío = todo el proyecto.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Variante: alcance del que hereda documentación; el `documented_commit`
    /// de su manifiesto es la base con la que se compara.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_of: Option<String>,
    /// Variante: OID del core del que hereda, si no se toma del manifiesto de
    /// `variant_of` (ver [`core_baseline`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_commit: Option<String>,
}

impl TrackingManifest {
    /// Mismos campos salvo `documented_commit` (la base avanza al aprobar;
    /// sirve para reconocer un cierre interrumpido sin rechazarlo).
    pub fn same_except_commit(&self, other: &Self) -> bool {
        self.scope == other.scope
            && self.project_id == other.project_id
            && self.output_dir == other.output_dir
            && self.paths == other.paths
            && self.variant_of == other.variant_of
            && self.core_commit == other.core_commit
    }

    /// Variante de otro alcance (hereda su documentación).
    pub fn is_variant(&self) -> bool {
        self.variant_of.is_some() || self.core_commit.is_some()
    }

    /// ¿Revisa este alcance la ruta `rel`? Un componente, sus `paths`; el
    /// alcance principal (sin `paths`), todo lo que no es de un componente de
    /// `scopes` (los alcances activos).
    pub fn covers(&self, scopes: &[TrackingManifest], rel: &str) -> bool {
        if self.paths.is_empty() {
            !scopes
                .iter()
                .any(|s| !s.paths.is_empty() && s.covers_own(rel))
        } else {
            self.covers_own(rel)
        }
    }

    fn covers_own(&self, rel: &str) -> bool {
        self.normalized_paths().iter().any(|p| inside(rel, p))
    }

    /// `output_dir` normalizado (`./knowledge/x/` → `knowledge/x`).
    pub fn output(&self) -> String {
        crate::config::normalize_inner_path(&self.output_dir)
            .unwrap_or_else(|| self.output_dir.clone())
    }

    /// ¿Es suya la nota `rel` (relativa a la raíz)? Dentro de su `output_dir`
    /// y no dentro del de otro alcance anidado en él: el principal no toca
    /// las notas de los componentes que viven en su subárbol.
    pub fn owns_note(&self, scopes: &[TrackingManifest], rel: &str) -> bool {
        let own = self.output();
        inside(rel, &own)
            && !scopes.iter().any(|s| {
                let other = s.output();
                s.scope != self.scope && other != own && inside(&other, &own) && inside(rel, &other)
            })
    }

    /// `paths` normalizadas (`./api/` → `api`); las inválidas las rechaza
    /// la validación antes de usarlas.
    fn normalized_paths(&self) -> Vec<String> {
        self.paths
            .iter()
            .filter_map(|p| crate::config::normalize_inner_path(p))
            .collect()
    }
}

/// `rel` es `dir` o está dentro de él.
fn inside(rel: &str, dir: &str) -> bool {
    rel == dir || rel.starts_with(&format!("{dir}/"))
}

/// Identificador de alcance válido: mismo alfabeto que los ids de proyecto
/// (§12), porque forma parte de ids de tarea y de rutas (`applies_to` de las
/// notas usa los mismos).
pub fn is_valid_scope(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Ruta relativa del manifiesto de `scope` (para mensajes).
pub fn manifest_rel(scope: &str) -> String {
    format!("{TRACKING_DIR}/{scope}.toml")
}

/// Ruta del manifiesto de `scope` en el checkout.
pub fn manifest_path(root: &Path, scope: &str) -> PathBuf {
    root.join(TRACKING_DIR).join(format!("{scope}.toml"))
}

/// Manifiestos activos del checkout: los que tienen su `[project].id`,
/// ordenados por alcance. Vacío si no hay ninguno (la mayoría de los
/// proyectos no usa seguimiento). Varios solo como componentes con `paths`
/// disjuntas, más como mucho un principal sin `paths`. No sigue
/// symlinks: un manifiesto enlazado fuera del repositorio daría acceso de
/// escritura fuera del alcance.
pub fn load(project: &Project) -> Result<Vec<TrackingManifest>> {
    let id = &project.config.project.id;
    let mine: Vec<TrackingManifest> = load_all(project)?
        .into_iter()
        .filter(|m| &m.project_id == id)
        .collect();
    for m in &mine {
        validate(project, m)?;
    }
    if mine.len() > 1 {
        validate_components(project, &mine)?;
    }
    Ok(mine)
}

/// Varios alcances activos: componentes con `paths` disjuntas y, como mucho,
/// un alcance principal sin `paths` que cubre el resto (p. ej. el core y la
/// carpeta de configuración de cada cliente). Los `output_dir` de los
/// componentes no se solapan entre sí y pueden quedar dentro del principal,
/// nunca al revés: cada archivo y cada nota tienen un único dueño.
fn validate_components(project: &Project, scopes: &[TrackingManifest]) -> Result<()> {
    let principals: Vec<&TrackingManifest> = scopes.iter().filter(|m| m.paths.is_empty()).collect();
    if let [_, extra, ..] = principals.as_slice() {
        let files: Vec<String> = principals.iter().map(|m| manifest_rel(&m.scope)).collect();
        return Err(Error::InvalidConfig(t!(
            "core.tracking.ambiguous",
            id = project.config.project.id,
            files = files.join(", "),
            file = manifest_rel(&extra.scope)
        )));
    }
    let overlap = |a: &TrackingManifest, b: &TrackingManifest| {
        Err(Error::InvalidConfig(t!(
            "core.tracking.components_overlap",
            a = manifest_rel(&a.scope),
            b = manifest_rel(&b.scope)
        )))
    };
    let components: Vec<&TrackingManifest> =
        scopes.iter().filter(|m| !m.paths.is_empty()).collect();
    for (i, a) in components.iter().enumerate() {
        let out_a = a.output();
        for b in &components[i + 1..] {
            let out_b = b.output();
            let paths_b = b.normalized_paths();
            let paths_clash = a
                .normalized_paths()
                .iter()
                .any(|pa| paths_b.iter().any(|pb| inside(pa, pb) || inside(pb, pa)));
            if paths_clash || inside(&out_a, &out_b) || inside(&out_b, &out_a) {
                return overlap(a, b);
            }
        }
        // Dentro del subárbol del principal sí; igual o por encima, no.
        if let Some(principal) = principals.first() {
            if inside(&principal.output(), &out_a) {
                return overlap(a, principal);
            }
        }
    }
    Ok(())
}

/// Todos los manifiestos del directorio, activos o no (p. ej. los del core
/// en una variante), ordenados por alcance. Cada uno se parsea (un archivo
/// dañado aborta) y su `scope` debe coincidir con el nombre del archivo.
pub fn load_all(project: &Project) -> Result<Vec<TrackingManifest>> {
    let dir = project.root.join(TRACKING_DIR);
    match std::fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
        Ok(m) if !m.is_dir() => {
            return Err(Error::InvalidConfig(t!(
                "core.tracking.dir_invalid",
                path = TRACKING_DIR
            )));
        }
        Ok(_) => {}
    }
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let Some(text) = crate::fsutil::read_to_string_nofollow(&path)? else {
            continue;
        };
        let manifest: TrackingManifest = toml::from_str(&text).map_err(|e| {
            Error::InvalidConfig(t!(
                "core.tracking.manifest_parse",
                path = path.display(),
                error = e
            ))
        })?;
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if manifest.scope != stem {
            return Err(Error::InvalidConfig(t!(
                "core.tracking.scope_file_mismatch",
                file = format!("{TRACKING_DIR}/{stem}.toml"),
                value = manifest.scope
            )));
        }
        out.push(manifest);
    }
    Ok(out)
}

/// Base del core con la que se compara una variante: `core_commit` si lo
/// declara o, por defecto, el `documented_commit` del manifiesto de
/// `variant_of` (llega a la variante con cada merge del core). `None` si no
/// es una variante. Lo que no difiere de esa base es heredado: lo documenta
/// el core.
pub fn core_baseline(project: &Project, manifest: &TrackingManifest) -> Result<Option<String>> {
    if !manifest.is_variant() {
        return Ok(None);
    }
    if let Some(commit) = &manifest.core_commit {
        return Ok(Some(commit.clone()));
    }
    let core_scope = manifest.variant_of.as_deref().unwrap_or(CORE_SCOPE);
    match load_all(project)?
        .into_iter()
        .find(|m| m.scope == core_scope)
    {
        Some(core) if is_full_oid(&core.documented_commit) => Ok(Some(core.documented_commit)),
        _ => Err(Error::InvalidConfig(t!(
            "core.tracking.core_baseline_missing",
            file = manifest_rel(&manifest.scope),
            core = manifest_rel(core_scope)
        ))),
    }
}

/// Revisa el manifiesto activo contra el proyecto: alcance válido, OIDs
/// exactos y `output_dir` dentro del vault.
fn validate(project: &Project, m: &TrackingManifest) -> Result<()> {
    let file = manifest_rel(&m.scope);
    if !is_valid_scope(&m.scope) {
        return Err(Error::InvalidConfig(t!(
            "core.tracking.scope_invalid",
            file = file,
            value = m.scope
        )));
    }
    if !is_full_oid(&m.documented_commit) {
        return Err(Error::InvalidConfig(t!(
            "core.tracking.documented_commit_invalid",
            file = file
        )));
    }
    // El core nunca es variante de otro alcance (ni de sí mismo).
    if m.is_variant() && (m.scope == CORE_SCOPE || m.variant_of.as_deref() == Some(&m.scope)) {
        return Err(Error::InvalidConfig(t!(
            "core.tracking.core_commit_in_core",
            file = file
        )));
    }
    if m.core_commit.as_deref().is_some_and(|c| !is_full_oid(c)) {
        return Err(Error::InvalidConfig(t!(
            "core.tracking.core_commit_invalid",
            file = file
        )));
    }
    // `paths`: rutas relativas dentro del proyecto, sin `..` ni absolutas.
    if let Some(bad) = m
        .paths
        .iter()
        .find(|p| crate::config::normalize_inner_path(p).is_none())
    {
        return Err(Error::InvalidConfig(t!(
            "core.tracking.paths_invalid",
            file = file,
            value = bad
        )));
    }
    let knowledge =
        crate::config::normalize_inner_path(&project.config.paths.knowledge).unwrap_or_default();
    let output = crate::config::normalize_inner_path(&m.output_dir).unwrap_or_default();
    if output.is_empty() || !inside(&output, &knowledge) {
        return Err(Error::InvalidConfig(t!(
            "core.tracking.output_dir_invalid",
            file = file,
            value = m.output_dir,
            knowledge = project.config.paths.knowledge
        )));
    }
    // Una variante nunca documenta el vault raíz: solaparía al core.
    if m.is_variant() && output == knowledge {
        return Err(Error::InvalidConfig(t!(
            "core.tracking.output_dir_variant_root",
            file = file,
            value = m.output_dir
        )));
    }
    Ok(())
}

/// OID completo en minúsculas: 40 hex (SHA-1) o 64 hex (SHA-256). El
/// manifiesto solo acepta OIDs exactos, nunca refs ni abreviaturas — la
/// base del lote no puede depender de lo que una ref signifique mañana.
fn is_full_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Avanza `documented_commit` a `new_oid` conservando el formato y los
/// comentarios del archivo (solo se reescribe ese campo).
///
/// `expected` es el snapshot guardado en el lote: si cualquier campo del
/// manifiesto actual difiere, se rechaza sin escribir — nadie mueve la base
/// a ciegas sobre un manifiesto que alguien editó.
pub fn advance_documented_commit(
    project: &Project,
    expected: &TrackingManifest,
    new_oid: &str,
) -> Result<()> {
    let path = manifest_path(&project.root, &expected.scope);
    let file = manifest_rel(&expected.scope);
    let text = crate::fsutil::read_to_string_nofollow(&path)?.unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| Error::InvalidConfig(e.to_string()))?;
    let current: TrackingManifest = toml::from_str(&text).map_err(|e| {
        Error::InvalidConfig(t!(
            "core.tracking.manifest_parse",
            path = path.display(),
            error = e
        ))
    })?;
    if &current != expected {
        return Err(Error::Validation(t!(
            "core.tracking.manifest_changed",
            file = file
        )));
    }
    // Conserva espacios y comentarios del valor, sin reutilizar su representación anterior.
    let mut value = toml_edit::Value::from(new_oid);
    if let Some(previous) = doc.get("documented_commit").and_then(|i| i.as_value()) {
        *value.decor_mut() = previous.decor().clone();
    }
    doc["documented_commit"] = toml_edit::Item::Value(value);
    crate::fsutil::write_in_root(&project.root, &path, doc.to_string().as_bytes())?;
    Ok(())
}
