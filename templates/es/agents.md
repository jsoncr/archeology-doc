## Contexto para agentes (archeology-doc)

Este proyecto está documentado con **archeology-doc**. El conocimiento vive en
`{{ knowledge_dir }}/` (vault Markdown compatible con Obsidian).

### Al iniciar una sesión

1. Lee `{{ knowledge_dir }}/00-overview.md`.
2. Lee la memoria estable: `{{ knowledge_dir }}/memory/facts.md`, `conventions.md`,
   `decisions.md` y `open-questions.md`.
3. Revisa los hallazgos abiertos en `{{ knowledge_dir }}/findings/` (`state: open`).
4. Antes de cambiar una zona del código, ejecuta `adoc context <ruta> --format markdown`
   (o `--format json`): sus notas, hallazgos abiertos, tests y dependencias en una llamada.

### Al cambiar código

Mantén la documentación al día en la misma sesión, sin rehacer el plan:

1. Antes de tocar una zona, `adoc context <ruta>` (ver arriba).
2. Al terminar el cambio, ejecuta `adoc sync`. Lo que hace depende de si el
   proyecto usa seguimiento versionado (manifiestos en `archeology-doc.tracking/`):
   - Sin seguimiento: marca `status: stale` solo las notas que citan los
     archivos que cambiaste, reabre sus tareas y crea tareas `UPD-<módulo>`
     para el código nuevo que ninguna nota cita.
   - Con seguimiento: no marca `stale`; con los cambios ya confirmados en git
     crea un lote de tareas `UPD-<alcance>-…`, una por nota destino. Si el
     proyecto tiene varios alcances (p. ej. `backend` y `frontend`), usa
     `adoc sync --scope <alcance>`.
3. Por cada nota marcada `stale`: corrige lo que cambió, actualiza `sources`
   con `ruta:línea` y `updated`, y vuelve a ponerle `status: draft`.
4. Por cada tarea `UPD-…`: documenta los archivos de `# Lee` en la nota de
   `# Produce` (y agrégalos a `sources`) o déjala para `adoc inspect`. En una
   tarea de un lote, registra además la evidencia que pide `# Verificación`.
5. Cierra cada tarea que resolviste con `adoc task done <id>` (valida la nota).
   No ejecutes `adoc plan --force` por un cambio puntual.

Si el cambio altera comportamiento o configuración documentable:

- Destino: indica qué notas o documentos deben reflejarlo, o justifica por
  qué ninguno cambia.
- Alcance: con seguimiento, escribe solo en el `output_dir` de tu alcance (el
  manifiesto de `archeology-doc.tracking/` con el `project_id` de
  `archeology-doc.toml`; con varios, el que cubre los archivos que cambiaste).
  No edites notas de otros alcances: en una variante, las del core; en un
  componente, las de otro. Una nota común que solo aplica a algunos clientes
  lo declara en su frontmatter: `applies_to: [<alcance>, …]`.
- Evidencia: registra el commit que lo introduce (hash y resumen del cambio).
- Nunca apruebes (`adoc sync --approve`) ni descartes (`--discard`) un lote en
  nombre del usuario: solo el usuario lo decide.

### Al terminar una sesión

- Crea `{{ knowledge_dir }}/memory/sessions/<AAAA-MM-DD>-<tema>.md` (memoria
  temporal, plantilla `_templates/session.md`) con lo aprendido.
- Solo lo **verificado en el código** pasa a la memoria estable, como entrada
  `- <AAAA-MM-DD> · <afirmación> · fuente: <ruta:línea>`.

### Reglas

- Cita cada afirmación con `ruta:línea`; si no puedes verificarla, márcala
  `confidence: low`.
- Las reglas de negocio documentadas están en `{{ knowledge_dir }}/features/` y
  `{{ knowledge_dir }}/modules/`.
- Nunca modifiques `openspec/specs/` directamente; los cambios van en
  `openspec/changes/`. Al implementar o archivar un cambio, documenta el
  resultado en el vault (skill `openspec-docs`).
- No edites notas con `locked: true` ni el contenido de las regiones
  `<!-- archeology-doc:begin ... -->`: solo archeology-doc las regenera.
- Escribe las notas en español.
