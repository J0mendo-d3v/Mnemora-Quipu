# Hindsight adoption round 2 — write-boundary per-item validator + cold invalidation archive

Status: in flight · Registered 2026-12-04 on top of `d9d61a6` (r1: 7de4b5a) · Round is F2 (RE doc §9.2 candidates 5+6; r1 closed candidates 1–3)

## Specs

- **S1** (RE doc §9.2-5, user-approved 2026-12-04): validador de operaciones en la frontera de escritura, veredicto **por ítem** (no por lote), booleano + enriquecimiento opcional; número equivocado de veredictos = **error**, no "aceptar todo" (RE doc §11 HSI-011/012/013, con remapeo de referencias al superviviente correcto, nunca al siguiente por posición).
- **S2** (RE doc §9.2-6): archivo frío de invalidados con *revert* sin pérdida — invalidar **mueve** la fila al archivo (no marca), guarda las referencias que nadie más puede reconstruir (equipos/entidades/aristas), embedding **no** se duplica; recall caliente no ve filas invalidadas ni necesita filtrarlas (HSI-014/015).
- **S3** (D15, frozen): la revisión humana queda como el decide-hoe真情; el validador por-ítem es el punto de inserción de `quipu_review` en la escritura, no reemplazo (la cola nunca auto-mergea).
- **S4** (D24-H3, frozen): con `quipu_link` como único autor de aristas de puente, el archivo frío no es optimización sino **condición de que "deshacer" exista**.
- **S5** (RE doc §11 transversal): interfaz pública siempre, cero LLM, cero git-history; suites completas verdes por PRESERVE.

## Tasks

- **T1** [S1,S3] — route: writer — commit: (pending) — escritura por lotes con veredicto por ítem: `POST /capture`-batch (o el flujo equivalente que el director de ingesta exponga — el writer ancla el flujo real) acepta por ítem un veredicto; desbalance = error observable, cero escrituras. Referencias internas del lote remapeadas al superviviente correcto. Tests HSI-011/012/013.
- **T2** [S2,S4] — route: writer — commit: (pending) — archivo frío: invalidación mueve la fila (nueva tabla `mq_facts_archive` o forma equivalente que conserve entidades + evidencias + aristas causales + provenance); **revert** devuelve todo intacto (embedding recalculable no duplicado); recall caliente exento de filtración. Tests HSI-014/015.
- **T3** [S1,S2] — route: writer — commit: (pending) — docs: install.md (nuevo flujo de escritura/invalidación), plan.md §9 estampa candidates 5–6 cerrados; actualiza la política §10 si la palabra "revert" gana mecánica.

## Log

- **L1** (2026-12-04): user approved r1+ r2 as the plan («concuerdo con tu planteamiento, vamos¡¡¡»); r2 triggers on r1 close (CI green d9d61a6). Source anchor: RE doc §9.2-5/6, rejected-list backdrop §12 (auto-entity-resolution stays rejected; the validator is human-paired by S3).
