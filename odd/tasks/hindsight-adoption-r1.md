# Hindsight adoption round 1 — token-ranked budget + provenance budget + cap_per_source

Status: in flight · Registered 2026-12-04 on top of `b9bd3de` · Round is F1 (§9.2 candidates 1+2+3 of the hindsight RE doc)

## Specs

- **S1** (hindsight RE doc §9.2-1, adopted by user 2026-12-04): "Presupuesto de tokens en orden de ranking, con `truncated` y suelo de uno — ADOPTAR TAL CUAL" — se gasta en orden de ranking, un hecho grande se salta a sí mismo sin expulsar a los pequeños, un suelo de uno evita la respuesta vacía, `max_tokens=0` significa "sin hechos", y el resultado informa coste y truncamiento.
- **S2** (RE doc §9.2-2): idéntico presupuesto aplicado al mapa de procedencia (`truncated` distingue "no cupo" de "no existe").
- **S3** (RE doc §9.2-3): `cap_per_source` antes de la fusión RRF — el tope por brazo evita que un brazo (grafo) desplome la diversidad del pool. **El valor por defecto queda en 0 (desactivado)** como en Hindsight hasta medir nuestra distribución.
- **S4** (RE doc §11): RED es HSI-001…HSI-008 con criterio exacto por caso, verificado por interfaz pública (nunca almacenamiento interno), sin git-history ni LLM.
- **S5** (frozen D28-P5): el presupuesto es config-driven, cada superficie de lectura lo respeta.

## Tasks

- **T1** [S1] — route: writer — commit: (pending) — token-ranked budget en la capa de retrieval (engine o daemon HTTP según el flujo real de `quipu_search`; el explorer ancla el writer); preserva el presupuesto en bytes existente (D28-P5, presupuesto primario) y añade el corte por tokens con `truncated` + floor-of-one + `max_tokens=0` ⇒ sin hechos. Tests HSI-001/2/3/4/5.
- **T2** [S2] — route: writer — commit: (pending) — presupuesto idéntico sobre el mapa de procedencia de cada respuesta (facts de trace, evidences); `truncated` del mapa incluido. Tests HSI-006.
- **T3** [S3] — route: writer — commit: (pending) — `cap_per_source` en el fusionador RRF (config `default 0`), solo para el brazo de grafo vs FTS5. Tests HSI-007/008.
- **T4** [S1,S2,S3] — route: parent — commit: (pending) — docs: plan.md §9 backlog estamps candidate closure + install.md si la config queda expuesta.

## Log

- **L1** (2026-12-04): user: «concuerdo con tu planteamiento, vamos¡¡¡» — round 1 (candidates 1+2+3) approved; round 2 (5+6) stays queued behind it; S2 register rule: RE doc is recommendation source, user decided.
