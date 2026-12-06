# Mnemora-Quipu — adenda de mejoras técnicas corroboradas

**Complemento de:** `MNEMORA_QUIPU_PLAN_MEJORAS_INTELIGENCIA_CODIGO.md`  
**Base técnica revisada:** snapshot de Mnemora-Quipu 1.5.1.  
**Propósito:** incorporar mejoras adicionales que no quedaron desarrolladas en el plan de 17 puntos, sustentadas por implementaciones técnicas observables, estándares o documentación primaria.  
**Alcance:** este documento no reemplaza ni reenumera las 17 mejoras anteriores. Continúa la numeración desde la 18.

---

## 1. Criterio de rigor

Para evitar convertir ideas interesantes en requisitos sin fundamento, cada propuesta se clasifica así:

- **Falencia comprobada en el snapshot:** la estructura o el flujo revisado no contiene la capacidad descrita.
- **Capacidad complementaria:** amplía una mejora anterior sin duplicarla.
- **Fundamento técnico externo:** existe un estándar, documentación oficial o implementación reconocida que demuestra que el mecanismo es técnicamente viable y define sus límites.
- **Propuesta para Mnemora:** diseño recomendado; no se presenta como una función ya implementada ni como una garantía de resultado.

Las ausencias se expresan como «no encontré esta capacidad en el snapshot revisado». No significan que ninguna rama futura o cambio posterior pueda contenerla.

## 2. Mejoras adicionales

## Mejora 18. Resolver módulos de acuerdo con las reglas reales del proyecto

**Tipo:** ampliación de la mejora 1 — resolución de imports y referencias.

### Falencia comprobada

Mnemora guarda referencias de importación en `mq_unresolved_refs`, pero el flujo revisado no contiene todavía un resolver integral que aplique las reglas declaradas por cada proyecto. La captura de un especificador de importación no basta para saber qué archivo, paquete o símbolo resuelve realmente ese import.

### Qué debe añadirse

Crear un `ModuleResolutionProvider` por ecosistema que interprete la configuración del proyecto, en lugar de limitarse a concatenar rutas relativas.

Debe contemplar, según el lenguaje:

- TypeScript/JavaScript: `tsconfig.json`, `jsconfig.json`, `paths`, `baseUrl` cuando corresponda, `package.json` con `exports` e `imports`, condiciones `import`/`require`, extensiones y resolución compatible con Node o bundlers.
- Rust: miembros de Cargo workspace, nombres de crate y rutas de módulos.
- Go: módulo declarado en `go.mod`, submódulos y paquetes del workspace.
- Otros lenguajes: manifiestos y reglas de resolución propias, implementadas sólo cuando exista evidencia suficiente.

La resolución debe distinguir:

- `resolved`: existe un destino único y respaldado por las reglas del proyecto.
- `ambiguous`: hay varios destinos plausibles.
- `unresolved`: no se pudo identificar un destino.
- `external`: la dependencia pertenece a un paquete externo no indexado como código fuente local.
- `virtual`: el módulo lo proporciona el framework o el compilador, no un archivo del checkout.

### Precaución importante

No se debe asumir que un alias configurado en TypeScript cambia cómo el runtime ejecuta el import. La documentación oficial advierte que `paths` informa al resolver de TypeScript, pero no reescribe el import emitido; también advierte que usar `paths` para simular paquetes de un monorepo puede saltarse reglas de `package.json` como `exports`. Por eso el resolver debe distinguir la resolución del compilador y la resolución efectiva del runtime o bundler.

### Beneficio

El grafo podrá representar dependencias más fieles al build real, reducirá relaciones falsas y dará una base fiable para `Code Guide`, `Code Impact` y el análisis de límites entre módulos.

### Criterios de aceptación

1. Fixtures para imports relativos, alias, re-exports, `exports` condicionales y workspaces.
2. El resolver nunca convierte una coincidencia por nombre en una relación confirmada.
3. Cada relación guarda configuración aplicada, archivo de origen, destino, estado y evidencia.
4. Un cambio en un manifiesto invalida únicamente las resoluciones afectadas.
5. Los módulos externos y virtuales no se presentan como archivos locales ausentes.

**Fundamento técnico:** la referencia de módulos de TypeScript documenta `paths`, `baseUrl`, condiciones de `package.json`, resolución por `exports`/`imports` y las diferencias entre la resolución del compilador y el comportamiento del runtime [2].

## Mejora 19. Incorporar proveedores semánticos opcionales mediante LSP

**Tipo:** complemento de la mejora 2 — grafo de llamadas y relaciones semánticas.

### Falencia comprobada

El Code Graph actual extrae declaraciones mediante Tree-sitter y registra imports pendientes. No encontré una integración con Language Server Protocol (LSP) ni una fuente de relaciones semánticas obtenidas del análisis del compilador o del servidor de lenguaje.

Un parser sintáctico puede identificar una llamada por su forma, pero no siempre puede resolver con certeza el símbolo destino cuando existen sobrecargas, interfaces, genéricos, aliases, dispatch dinámico o nombres repetidos.

### Qué debe añadirse

Diseñar un `SemanticProvider` opcional que consulte servidores de lenguaje disponibles para obtener evidencia de:

- definición y referencias;
- llamadas entrantes y salientes;
- implementaciones de interfaces o métodos abstractos;
- jerarquía de tipos cuando el servidor lo soporte;
- diagnósticos de resolución relevantes para una consulta.

El proveedor no debe sustituir Tree-sitter. Debe complementarlo:

1. Tree-sitter continúa siendo la base rápida y local de indexación estructural.
2. El proveedor LSP se consulta bajo demanda para símbolos y relaciones importantes.
3. Las relaciones LSP se guardan con el servidor, versión, checkout, revisión, URI, rango y momento de obtención.
4. Si el servidor no está disponible, la herramienta usa evidencia sintáctica y declara el nivel de certeza.
5. Las consultas pueden devolver resultados parciales si el servidor tarda o no soporta la capacidad.

### Beneficio

Mejora la precisión del análisis de callers, implementaciones, referencias y tipos sin obligar a mantener un analizador semántico completo para cada lenguaje dentro de Mnemora.

### Criterios de aceptación

- Probar al menos un proveedor LSP para un lenguaje prioritario.
- Diferenciar visual y programáticamente relaciones `compiler_resolved`, `lsp_resolved`, `syntax_inferred` y `unresolved`.
- No persistir relaciones semánticas sin asociarlas a un checkout y revisión concretos.
- Si LSP y Tree-sitter discrepan, conservar la discrepancia y no fusionar silenciosamente las relaciones.
- Permitir operar sin ningún servidor LSP instalado.

**Fundamento técnico:** LSP 3.16 define `textDocument/prepareCallHierarchy`, `callHierarchy/incomingCalls` y `callHierarchy/outgoingCalls`; LSP 3.17 añade capacidades como jerarquía de tipos. La especificación admite resultados parciales para llamadas entrantes y salientes [1].

## Mejora 20. Construir un grafo de rutas, handlers y enlaces de interfaz

**Tipo:** capacidad adicional del Code Graph; no equivale al grafo de llamadas general.

### Falencia comprobada

El esquema de Mnemora admite vocabulario de símbolos como `route` y `component`, pero en los extractores revisados no encontré una cadena especializada que relacione una ruta HTTP o una interacción de interfaz con su handler, servicio, componente y prueba.

Un grafo de llamadas no siempre puede reconstruir este recorrido: muchos frameworks conectan elementos a través de atributos, convenciones, metadatos, configuración, bindings o nombres de rutas.

### Qué debe añadirse

Crear relaciones tipadas para recorridos de extremo a extremo, por ejemplo:

```text
HTTP_ENDPOINT
  └── HANDLED_BY → Controller / Route Handler
        └── CALLS → Application Service
              └── CALLS → Repository / Gateway
                    └── READS_OR_WRITES → Data Model
```

Para interfaz:

```text
UI_ROUTE
  └── RENDERS → Page / Component
        └── BINDS_TO → State / ViewModel / Store
              └── EXECUTES → Command / Handler
                    └── CALLS → Application Service
```

Las relaciones iniciales pueden incluir:

- `EXPOSES_ENDPOINT` — un router o controlador publica una ruta;
- `HANDLED_BY` — una ruta HTTP llega a un método o handler;
- `USES_MIDDLEWARE` — una ruta utiliza middleware;
- `RENDERS` — una ruta presenta una página o componente;
- `BINDS_TO` — un elemento de interfaz se conecta a estado o propiedad;
- `EXECUTES_COMMAND` — un evento de UI activa un comando;
- `VALIDATES_INPUT` — un validador protege la entrada de un handler;
- `TESTED_BY` — la ruta o handler se prueba mediante un caso concreto.

Cada relación debe guardar su origen: declaración, atributo, llamada, configuración, binding o inferencia. No deben confundirse las rutas configuradas en código con las rutas que realmente expone una aplicación en ejecución.

### Beneficio

Permite responder preguntas verticales que un grafo de llamadas convencional resuelve mal:

- ¿Qué handler implementa `POST /api/orders`?
- ¿Qué servicios y repositorios se activan desde esta ruta?
- ¿Qué página o componente consume este endpoint?
- ¿Qué comandos de UI llaman a esta operación?
- ¿Qué pruebas cubren el recorrido?

### Criterios de aceptación

1. Iniciar con un framework HTTP y uno de interfaz usados en proyectos reales del usuario.
2. Normalizar método y ruta, manteniendo parámetros, restricciones y rutas alternativas como evidencia.
3. Resolver rutas de controlador más atributos de método sin perder la plantilla final.
4. No afirmar que un endpoint está activo si sólo se ha encontrado una declaración estática.
5. Crear pruebas de fixtures para handlers directos, rutas combinadas, middleware y bindings.

**Fundamento técnico:** Express define los endpoints combinando ruta y método HTTP con una función handler; ASP.NET Core combina plantillas de ruta del controlador y de la acción para mapear URLs a métodos. Estas relaciones son explícitas y aptas para una representación tipada [3][4].

## Mejora 21. Identificar casos de prueba concretos, no sólo archivos de prueba

**Tipo:** precisión adicional de la mejora 9 — asociación de pruebas.

### Falencia comprobada

El plan anterior propone relacionar símbolos con archivos de prueba. El siguiente nivel es identificar el caso de prueba y el rango exacto que ejercita la unidad, no entregar siempre un archivo completo.

En el snapshot de Mnemora no encontré un índice de casos individuales (`test`, `it`, `describe`, pruebas parametrizadas) enlazados con símbolos mediante la resolución de imports y llamadas.

### Qué debe añadirse

Cada caso de prueba debe tener identidad estable y guardar:

- framework y nombre del caso;
- archivo y rango de líneas;
- suite o grupo padre;
- símbolos importados y símbolos invocados;
- fixtures, mocks o setup relevante cuando pueda identificarse;
- relación confirmada o inferida con la unidad bajo prueba;
- resultado de ejecución más reciente, si existe evidencia dinámica.

`Code Impact` y `Code Guide` deberían poder recuperar el caso de prueba concreto y sólo ampliar al archivo entero cuando no sea posible aislar el rango.

### Beneficio

Reduce el contexto irrelevante, mejora la selección de pruebas y permite que un agente entienda qué comportamiento está cubriendo una prueba antes de modificarlo.

### Criterios de aceptación

- Reconocer funciones de prueba y suites anidadas en un framework inicial.
- Resolver imports renombrados y evitar falsos vínculos por shadowing de variables locales.
- Devolver rango exacto, nombre del caso y evidencia de por qué se asoció.
- Distinguir `test_candidate` de `test_confirmed`.
- Si el análisis es ambiguo, recomendar el archivo como candidato sin afirmar cobertura.

## Mejora 22. Añadir análisis de flujo de datos y taint tracking

**Tipo:** capacidad nueva de análisis; separada del grafo de llamadas.

### Falencia comprobada

El Code Graph revisado representa declaraciones y está previsto que evolucione hacia relaciones de llamadas y dependencias. No encontré análisis interprocedimental de propagación de valores, fuentes no confiables, sanitizadores y destinos sensibles.

Un camino de llamadas no demuestra que un dato concreto viaje por ese camino. Para detectar riesgos de seguridad hace falta un modelo de flujo de datos.

### Qué debe añadirse

Crear un subsistema opcional `DataFlow Intelligence` para responder preguntas como:

- ¿Puede una entrada HTTP controlada por el usuario llegar a una consulta SQL?
- ¿Puede un parámetro llegar a una ejecución de comandos?
- ¿Puede una ruta controlada por el usuario alcanzar una operación de archivos?
- ¿Puede contenido no confiable llegar a HTML sin escapar?
- ¿Puede un secreto o dato sensible terminar en logs o telemetría?

Conceptos mínimos:

- **Source:** origen de dato no confiable o sensible;
- **Propagation:** asignaciones, parámetros, retornos y llamadas que propagan el dato;
- **Sanitizer:** transformación o validación que elimina una condición de riesgo;
- **Sink:** operación sensible que consume el dato;
- **Path evidence:** secuencia verificable source → propagation → sink;
- **Flow state:** propiedades que pueden persistir o cambiar a lo largo del camino.

No construiría desde cero un motor general de taint tracking en la primera etapa. Evaluaría un proveedor especializado como adaptador opcional y guardaría sus hallazgos como evidencia versionada ligada al commit y a los hashes de archivos.

### Beneficio

Mnemora pasaría de entender principalmente la estructura del programa a poder identificar ciertos recorridos de datos peligrosos. Esto es útil para revisión de seguridad, cambios en autenticación, APIs, persistencia, archivos, comandos y manejo de información sensible.

### Criterios de aceptación

1. Elegir un caso de uso de seguridad concreto y un lenguaje inicial.
2. Definir sources, sinks y sanitizers explícitos, revisables y versionados.
3. Exigir un camino de evidencia; no crear alertas únicamente por proximidad de símbolos.
4. Mostrar falsos positivos, supuestos y pasos no resueltos.
5. Ejecutar fixtures positivos y negativos, incluyendo sanitización válida y parcial.
6. Mantener este subsistema opt-in y fuera del camino crítico de cada consulta ordinaria.

**Fundamento técnico:** CodeQL documenta análisis de flujo de datos interprocedimental, taint tracking, fuentes, sinks, sanitizadores y consultas de caminos que visualizan la propagación de información. También documenta que los estados de flujo permiten modelar sanitización parcial con más precisión que una simple etiqueta booleana [5].

## Mejora 23. Convertir reglas arquitectónicas en contratos ejecutables

**Tipo:** ampliación de las mejoras 6, 7 y 8 — perfil, patrones y revisión del diff.

### Falencia comprobada

El plan anterior propone detectar arquitectura y registrar patrones confirmados. Eso no equivale todavía a tener un conjunto versionado de reglas que se pueda ejecutar como prueba y que defina qué dependencias están permitidas o prohibidas.

Una recomendación de arquitectura explica cómo se suele construir algo. Un contrato arquitectónico determina qué estructura no debe violarse.

### Qué debe añadirse

Definir un formato declarativo, por ejemplo `mnemora-architecture.toml`, con reglas como:

- `domain` no puede depender de `infrastructure`;
- `application` puede depender de `domain`, pero no de `presentation`;
- `adapters` implementan puertos definidos por el núcleo;
- un bounded context no puede importar internals de otro;
- determinados módulos no pueden tener dependencias circulares;
- los módulos públicos deben depender de contratos, no de implementaciones concretas.

Cada regla debe incluir:

- identificador estable y versión;
- alcance de archivos o módulos;
- dependencia permitida o prohibida;
- severidad (`error`, `warning`, `info`);
- excepciones aprobadas con propietario, motivo y expiración;
- evidencia exacta que explica la violación.

El `Diff Guard` debe revisar reglas afectadas por el diff. El CI debe ejecutar el conjunto completo o una selección incremental con resultado reproducible.

### Beneficio

La arquitectura deja de depender exclusivamente de instrucciones en prompts o conocimiento tácito. Mnemora podría advertir o bloquear regresiones de diseño antes de que se consoliden.

### Criterios de aceptación

1. Crear reglas iniciales para las capas reales del propio Mnemora.
2. Detectar dependencias prohibidas y ciclos entre módulos.
3. Evitar bloquear el repositorio por reglas inferidas no confirmadas.
4. Soportar excepciones explícitas y con vencimiento.
5. Ejecutar las mismas reglas localmente y en CI.
6. Generar reportes con regla, origen, destino y evidencia.

**Fundamento técnico:** ArchUnit documenta pruebas de dependencias entre paquetes y clases, restricciones de capas, arquitecturas onion/hexagonal y detección de ciclos entre slices. El principio de convertir límites arquitectónicos en verificaciones automáticas está ampliamente establecido [6].

## Mejora 24. Versionar el extractor y la gramática del Code Graph

**Tipo:** mejora nueva de integridad e invalidación del índice.

### Falencia comprobada

La migración `005_code_graph.sql` registra en `mq_files` el scope, path, hash, lenguaje, tamaño, fecha de indexación, drift, indicador de generado y errores. No encontré un campo que identifique la versión del extractor, el parser o la revisión de reglas que produjo los símbolos.

Esto crea un riesgo: puede cambiar el código del parser y producir una extracción mejor, pero el contenido del archivo permanecer intacto. Si la planificación de sincronización sólo compara el archivo, el índice anterior podría seguir siendo considerado vigente.

### Qué debe añadirse

Persistir la procedencia de extracción:

- `parser_id`;
- `parser_version`;
- `grammar_revision`;
- `extractor_schema_version`;
- hash del manifiesto/configuración que afecta a la resolución;
- fecha y resultado de extracción.

La identidad efectiva de un resultado parseado debe considerar al menos:

`source_hash + language + parser_revision + extractor_schema_version + relevant_config_hash`.

Cuando cambia una de estas dimensiones, Mnemora debe programar una reindexación selectiva. No debe tratarlo como si el archivo fuente hubiese cambiado.

### Beneficio

Evita índices silenciosamente obsoletos cuando evolucione Tree-sitter, una gramática o un extractor. También permite comparar resultados de dos versiones de análisis y reproducir diagnósticos.

### Criterios de aceptación

- Incrementar una revisión de extractor en una prueba sin cambiar el archivo y verificar que se reparsea.
- Cambiar una configuración de alias y re-resolver sólo las referencias afectadas.
- Conservar el hash del archivo independiente de la versión del parser.
- Migrar filas antiguas a una revisión explícita `legacy/unknown` y no marcarlas falsamente como plenamente actuales.

## Mejora 25. Coordinar consultas concurrentes, deduplicarlas y devolver resultados parciales honestos

**Tipo:** mejora nueva de ejecución y rendimiento; complementa la consulta acotada del plan anterior.

### Falencia comprobada

El daemon limita conexiones HTTP concurrentes y el Store protege una conexión SQLite compartida mediante `Mutex`. No encontré una capa de coordinación que agrupe consultas idénticas en vuelo, cancele el trabajo cuando ya no haya consumidores o reutilice un resultado parcial de una consulta extensa.

Con varios agentes, dos consultas iguales pueden consumir recursos duplicados y competir por el acceso a la base de datos.

### Qué debe añadirse

Crear un `QueryCoordinator` con estas propiedades:

- **Single-flight:** una consulta idéntica en ejecución se calcula una vez y comparte su resultado entre los solicitantes.
- **Clave segura:** incluye scope, checkout/worktree, HEAD, consulta normalizada, tipo de operación y opciones relevantes.
- **Cancelación por consumidor:** cancelar un agente no cancela el trabajo compartido si otros agentes siguen esperando.
- **Presupuesto temporal:** cada tipo de consulta tiene un límite de tiempo y trabajo.
- **Checkpoints:** las consultas de alto coste pueden publicar un resultado parcial útil antes de terminar.
- **Partial contract:** la respuesta indica `complete`, `partial` o `unavailable`, junto con razones como timeout, límite de candidatos, archivo demasiado grande, error del proveedor o scope no verificable.
- **Evicción:** cachés y workers tienen límites de memoria y tiempo de inactividad.

### Beneficio

Reduce trabajo repetido y evita que el agente interprete una respuesta incompleta como si fuera exhaustiva. Es especialmente útil cuando el orquestador y varios subagentes consultan el mismo repositorio.

### Criterios de aceptación

1. Diez solicitudes concurrentes con la misma clave ejecutan una sola consulta.
2. Solicitudes con HEAD o worktree distintos nunca comparten resultados.
3. Cancelar un consumidor no afecta a los demás.
4. Al alcanzar el presupuesto se devuelve un resultado parcial tipado o una indisponibilidad explícita.
5. La métrica distingue trabajo ejecutado, trabajo compartido, espera, timeout y cancelación.
6. La caché se invalida ante cambios de snapshot, manifiestos o revisiones del extractor.

**Fundamento técnico:** el patrón `singleflight` documenta la supresión de ejecuciones duplicadas en vuelo: una función se ejecuta por clave y las llamadas concurrentes reciben el mismo resultado. Mnemora debe aplicar el principio con claves que incluyan el snapshot correcto del repositorio [9].

## Mejora 26. Incorporar evidencia dinámica de build, tests y cobertura

**Tipo:** ampliación de la mejora 17 — Event Store y aprendizaje por trayectorias.

### Falencia comprobada

Mnemora puede registrar cambios, conocimiento, referencias a código e incidentes. No encontré una ingestión de resultados reales de CI que relacione commit, ejecución, job, prueba fallida, cobertura y artefactos.

Un vínculo estático entre función y prueba sólo indica que probablemente están relacionadas. No demuestra que la prueba se ejecutó ni que pasó.

### Qué debe añadirse

Crear un `BuildEvidenceProvider` que acepte resultados de herramientas y plataformas de CI, comenzando por formatos interoperables:

- JUnit XML para resultados de pruebas;
- LCOV o Cobertura para cobertura;
- logs de build/test, con redacción y límites;
- metadatos del workflow/job y artefactos de ejecución.

Cada ejecución debe vincularse a:

- `repository_id`;
- `commit_sha`;
- branch y checkout cuando estén disponibles;
- workflow, job y run ID;
- versión de runtime/toolchain;
- identificador de prueba;
- estado, duración y resultado;
- artefactos y hash de los archivos importados.

No se debe almacenar un simple `test_passed=true` sin identificar en qué revisión y entorno se ejecutó.

### Beneficio

El agente podrá distinguir entre pruebas sugeridas, pruebas asociadas estáticamente y pruebas ejecutadas realmente. También podrá aprender qué pruebas tienden a fallar, qué archivos tienen cobertura y qué cambios introdujeron regresiones.

### Criterios de aceptación

1. Ingerir un archivo JUnit XML y asociarlo al commit exacto.
2. Ingerir cobertura y mapearla a archivos y, cuando sea posible, rangos/símbolos.
3. Diferenciar prueba no ejecutada, pasada, fallida, omitida y resultado desconocido.
4. Mantener resultados de distintas revisiones separados.
5. Evitar atribuir al commit actual los resultados de una ejecución sobre otro SHA.
6. Permitir purgar logs o contenidos sensibles sin destruir metadatos de procedencia no sensibles.

**Fundamento técnico:** GitHub Actions documenta que los artefactos de workflow pueden conservar logs, resultados de pruebas, fallos, capturas, rendimiento y cobertura después de completar un job. Esto proporciona un canal verificable para alimentar memoria de desarrollo con resultados reales [8].

## Mejora 27. Incorporar trazabilidad causal de extremo a extremo para las operaciones agénticas

**Tipo:** ampliación de las mejoras 15 y 17 — telemetría y Event Store.

### Falencia comprobada

El daemon ya mide solicitudes HTTP, duración, errores, uso y contadores por herramienta. Eso es observabilidad del servicio, pero no basta para reconstruir la causalidad de una tarea agéntica: qué recuperación de memoria influyó en qué decisión, qué herramienta produjo un cambio y qué ejecución de prueba validó ese cambio.

### Qué debe añadirse

Instrumentar las operaciones como una traza padre-hijo con `trace_id`, `span_id` y `parent_span_id`:

```text
user_task
  ├── agent_plan
  ├── memory_search
  ├── code_guide
  ├── code_inspect
  ├── tool_execution
  │     ├── git_diff
  │     └── file_edit
  ├── build_or_test
  └── task_evaluation
```

Atributos mínimos:

- sesión, tarea y agente/rol;
- operación y herramienta;
- scope, worktree y commit;
- duración, cola, caché y estado;
- tokens de entrada/salida cuando se conozcan;
- cantidad de memorias, símbolos o pruebas recuperados;
- errores, retries, timeout y cancelación;
- referencia a los eventos y artefactos correlacionados.

Las trazas deben guardar metadatos por defecto, no el contenido íntegro de prompts, código, consultas de memoria ni resultados de herramientas. La captura de contenido debe ser opcional, explícita y sujeta a redacción.

### Beneficio

Permite reconstruir por qué el agente tomó una decisión y cuánto contribuyó cada subsistema. También permite detectar si una recuperación de memoria fue utilizada, ignorada o perjudicial, y calcular coste/beneficio de cada herramienta.

### Criterios de aceptación

1. Una tarea con varias herramientas produce una traza correlacionada.
2. Un subagente conserva la relación causal con la tarea padre sin mezclar sesiones.
3. Las operaciones de memoria, recuperación, herramienta y agente tienen nombres y estados consistentes.
4. Los errores y cancelaciones quedan representados como eventos de la traza.
5. No se capturan prompts, resultados o registros de memoria por defecto.
6. Se puede navegar desde un resultado de CI hasta el cambio, tarea y operaciones que lo produjeron.

**Fundamento técnico:** las convenciones de OpenTelemetry para GenAI definen operaciones de agente, planificación, ejecución de herramientas, recuperación y memoria. La documentación también advierte que el contenido de consultas y registros de memoria puede ser sensible y debe estar condicionado por opt-in explícito [7].

---

## 3. Matriz de relación con el plan anterior

| Nueva mejora | Relación con el plan de 17 puntos | Qué añade realmente |
|---:|---|---|
| 18. Resolución según reglas reales | Amplía 1 y 13 | Resolver según compilador, runtime, paquetes y workspace; no sólo encontrar rutas. |
| 19. Proveedores LSP | Amplía 2 y 4 | Relaciones semánticas consultadas a demanda y diferenciadas de inferencias sintácticas. |
| 20. Grafo de rutas y UI | Nueva dimensión del Code Graph | Recorridos endpoint/handler/servicio y UI/binding/command. |
| 21. Casos de prueba exactos | Amplía 9 | Rango y nombre de test específico, no sólo archivo relacionado. |
| 22. Flujo de datos/taint | Nueva dimensión | Propagación source → sink con sanitizadores y evidencia de seguridad. |
| 23. Contratos arquitectónicos ejecutables | Amplía 6, 7 y 8 | Reglas versionadas, testeables y ejecutadas en CI. |
| 24. Revisión del parser | Nueva dimensión de integridad | Reindexación ante cambios del extractor aunque el archivo no cambie. |
| 25. Coordinador de consultas | Nueva dimensión operativa | Single-flight, cancelación, presupuestos y resultados parciales tipados. |
| 26. Evidencia dinámica CI | Amplía 17 | Resultados reales de build/test/cobertura ligados a commit. |
| 27. Trazas causales | Amplía 15 y 17 | Relación padre-hijo entre decisión, memoria, herramientas, cambios y validación. |

## 4. Priorización recomendada

No implementaría las diez mejoras al mismo tiempo. El orden recomendado es:

### P0 — Integridad del índice y de las consultas

- **24. Revisión del parser:** protege la validez del Code Graph a medida que evolucionan los extractores.
- **18. Resolución real de módulos:** completa el cimiento para relaciones entre símbolos y paquetes.
- **25. Coordinador de consultas:** reduce duplicación y hace explícitos los límites y resultados parciales.

### P1 — Precisión del análisis

- **19. Proveedor LSP:** obtener relaciones semánticas donde exista servidor disponible.
- **21. Casos de prueba exactos:** mejorar la selección y calidad del contexto.
- **20. Grafo de rutas y UI:** conectar recorridos de aplicación que no se explican sólo mediante llamadas.

### P2 — Gobernanza y seguridad

- **23. Contratos arquitectónicos ejecutables:** convertir límites de diseño en verificaciones repetibles.
- **22. Flujo de datos y taint:** incorporar seguridad como capacidad explícita, preferiblemente mediante proveedor opcional.

### P3 — Memoria basada en resultados reales

- **26. Evidencia dinámica CI:** distinguir lo inferido de lo ejecutado.
- **27. Trazas causales:** conectar el uso de memoria y herramientas con resultados de tareas.

---

## 5. Reglas de implementación para evitar sobreingeniería

1. **No crear otro grafo por cada mejora.** Las relaciones deben pertenecer al Code Graph o ser proyecciones especializadas con identidad y procedencia explícitas.
2. **No sustituir Tree-sitter.** LSP, compiladores y analizadores de flujo son proveedores complementarios, no dependencias obligatorias del arranque de Mnemora.
3. **No convertir inferencias en hechos.** Toda relación debe llevar origen, nivel de evidencia, versión del proveedor y revisión del checkout.
4. **No ejecutar análisis costosos en cada turno.** LSP, taint y análisis profundos deben ser bajo demanda, incrementales o activados por política.
5. **No confundir cobertura estática y dinámica.** La asociación de una prueba con un símbolo no demuestra que esa prueba haya pasado.
6. **No capturar contenido sensible por defecto.** Las trazas deben privilegiar IDs, hashes, contadores y estados; el contenido exige opt-in y redacción.
7. **No compartir resultados entre snapshots diferentes.** Las claves de caché y coordinación deben incluir checkout, HEAD y revisiones de parser/configuración.
8. **No bloquear CI con reglas inferidas.** Sólo las políticas arquitectónicas confirmadas pueden tener severidad de error.
9. **Medir antes y después.** Cada nueva capacidad debe demostrar precisión, latencia, coste y mejora en tareas reales.
10. **Mantener salida degradada honesta.** Si una fuente semántica, parser o job CI no está disponible, Mnemora debe reportar qué pudo comprobar y qué quedó sin verificar.

## 6. Arquitectura incremental resultante

Estas mejoras se integran en la arquitectura ya propuesta sin reemplazar los componentes existentes:

```text
                    PI / MCP / AGENTES
                            |
                     Cognitive Router
                            |
     +----------------------+----------------------+
     |                      |                      |
 Memory Intelligence   Code Intelligence   Document Intelligence
     |                      |                      |
 Knowledge Graph       Code Graph            Context7 / fuentes
 Episodios             - Module Resolver       documentales
 Decisiones            - LSP Provider
 User Intelligence     - Route/UI Graph
                       - Test Case Graph
                       - DataFlow Provider
                       - Architecture Policies
                            |
                    Cross-Graph / Evidence
                            |
              Event Store + CI Evidence Store
                            |
                 Causal Trace / Evaluation
                            |
                Adaptive Cognitive Engine
                            |
                  SQLite / daemon local
```

La figura es una arquitectura lógica: no exige desplegar cada bloque como proceso independiente ni crear bases de datos separadas.

## 7. Fuentes técnicas de corroboración

Estas referencias respaldan mecanismos concretos descritos en la adenda. No implican que Mnemora deba adoptar cada herramienta o dependencia íntegramente.

1. **Language Server Protocol 3.17 — Call Hierarchy.** Define la preparación de la jerarquía, llamadas entrantes y salientes y resultados parciales.  
   https://github.com/microsoft/language-server-protocol/blob/gh-pages/_specifications/lsp/3.17/language/callHierarchy.md

2. **TypeScript — Modules Reference.** Documenta `paths`, `baseUrl`, resolución de módulos, `package.json` `exports`/`imports` y advertencias sobre alias y workspaces.  
   https://www.typescriptlang.org/docs/handbook/modules/reference

3. **Express — Routing.** Describe la combinación de método HTTP, ruta y función handler.  
   https://expressjs.com/en/guide/routing/

4. **Microsoft Learn — Routing to controller actions in ASP.NET Core.** Documenta cómo las plantillas de ruta de controladores y acciones se combinan para mapear URLs a handlers.  
   https://learn.microsoft.com/en-us/aspnet/core/mvc/controllers/routing

5. **CodeQL — Data flow analysis and path queries.** Documenta análisis interprocedimental de flujo, taint tracking, sources, sinks, sanitizers y visualización de caminos.  
   https://codeql.github.com/docs/writing-codeql-queries/codeql-queries/  
   https://codeql.github.com/docs/writing-codeql-queries/creating-path-queries/  
   https://codeql.github.com/docs/codeql-language-guides/using-flow-labels-for-precise-data-flow-analysis/

6. **ArchUnit User Guide.** Documenta reglas sobre dependencias, capas, arquitecturas onion y ciclos entre slices.  
   https://www.archunit.org/userguide/html/000_Index.html

7. **OpenTelemetry Semantic Conventions for GenAI.** Define spans para operaciones de agentes, planificación, recuperación y memoria. El material consultado indica estado *Development*; las convenciones deben tratarse como guía evolutiva, no como contrato inmutable. También exige especial cuidado con la captura de contenido sensible.  
   https://github.com/open-telemetry/semantic-conventions-genai/blob/main/docs/gen-ai/gen-ai-agent-spans.md  
   https://github.com/open-telemetry/semantic-conventions-genai/blob/main/docs/gen-ai/gen-ai-spans.md

8. **GitHub Actions — Workflow artifacts.** Documenta la persistencia de logs, resultados de pruebas, fallos, métricas de rendimiento y cobertura como artefactos de ejecución.  
   https://docs.github.com/en/actions/concepts/workflows-and-actions/workflow-artifacts

9. **Go `singleflight` documentation.** Describe la supresión de trabajo duplicado para llamadas concurrentes con una misma clave. Se cita el patrón, no la obligación de incorporar Go a la implementación.  
   https://pkg.go.dev/golang.org/x/sync/singleflight

---

## 8. Conclusión

Las mejoras adicionales no consisten en sumar más herramientas visibles al agente. Buscan elevar la fiabilidad de lo que Mnemora sabe sobre un proyecto y conectar mejor el conocimiento estático con la ejecución real.

Las aportaciones más importantes son:

1. **Resolver con fidelidad al toolchain:** no basta con registrar imports; hay que entender las reglas reales del compilador, runtime y workspace.
2. **Consultar semántica real cuando esté disponible:** LSP puede complementar los parsers y reducir ambigüedad.
3. **Comprender recorridos verticales:** endpoint, handler, servicio, interfaz y prueba deben poder relacionarse.
4. **Separar llamadas de flujo de datos:** el análisis de seguridad requiere seguir valores, sanitizadores y sinks, no sólo funciones.
5. **Hacer ejecutable la arquitectura:** las convenciones confirmadas deben convertirse en contratos verificables.
6. **Mantener la procedencia del análisis:** una actualización del parser debe invalidar correctamente sus resultados derivados.
7. **Aprender de ejecuciones reales:** los resultados de CI y las trazas causales aportan evidencia que una inferencia estática no puede proporcionar.

La recomendación es incorporar esta adenda al backlog arquitectónico, no convertirla inmediatamente en una orden de implementación. Cada punto debe pasar por un pequeño diseño técnico, una prueba de concepto y criterios de aceptación antes de entrar al núcleo estable de Mnemora-Quipu.
