# Mnemora-Quipu: plan de mejoras para inteligencia de código y desarrollo

**Documento de diseño y evaluación técnica**  
**Base evaluada:** snapshot de Mnemora-Quipu 1.5.1, con cambios hasta el 5 de diciembre de 2026.  
**Propósito:** convertir el Code Graph actual en un subsistema de inteligencia operativa para el desarrollo de software, manteniendo la arquitectura cognitiva, la persistencia local y las reglas de control de Mnemora-Quipu.

---

## 1. Diagnóstico ejecutivo

Mnemora-Quipu ya dispone de una base técnica sólida:

- Núcleo en Rust y daemon local con API HTTP.
- Base SQLite propia, WAL y disciplina de escritura serializada.
- Knowledge Graph con entidades, hechos, relaciones, evidencias, procedencia, temporalidad y ciclo de vida.
- Code Graph basado en Tree-sitter, con símbolos, firmas, hashes de contenido, detección de deriva y varios paquetes de lenguajes.
- Referencias de importación pendientes de resolver.
- Recuperación híbrida de texto y grafo mediante FTS5, expansión limitada, RRF y señal ACT-R.
- Integración con Pi y MCP mediante herramientas `quipu_*`.
- Lectura de referencias episódicas y documentación de dependencias.
- Métricas operativas, contadores de uso, límites de bytes y pruebas de integración.

La principal debilidad no está en la persistencia ni en la representación de conocimiento. Está en la **inteligencia operativa del Code Graph**.

Actualmente Mnemora puede indexar declaraciones y mostrar símbolos de una ruta, pero todavía no dispone de una cadena completa que permita:

1. Entender una solicitud de cambio.
2. Encontrar dónde debe implementarse.
3. Inspeccionar una función y sus relaciones.
4. Calcular qué partes pueden verse afectadas.
5. Identificar las pruebas pertinentes.
6. Revisar el diff antes de concluir.
7. Transferir evidencia verificable entre agentes.
8. Medir si el contexto aportado realmente mejoró el resultado.
9. Conservar la trayectoria y el resultado como experiencia reutilizable.

La evolución propuesta no consiste en reemplazar el Code Graph ni añadir otra base de datos. Consiste en ampliar la información que extraemos, crear consultas especializadas sobre esa información y conectar el resultado con la memoria, la evidencia y el aprendizaje.

### Estado general

| Área | Estado actual | Madurez orientativa | Brecha principal |
|---|---|---:|---|
| Knowledge Graph | Implementado | Alta | Integración más profunda con cambios de código |
| Code Graph: archivos y símbolos | Implementado | Media-alta | Aún es principalmente estructural |
| Resolución de imports | Referencias pendientes almacenadas | Baja | Falta completar el ciclo de resolución |
| Grafo de llamadas | No implementado como relación persistente | Baja | No se conocen callers/callees de forma sistemática |
| Guía de navegación por intención | No implementada | Baja | No recomienda dónde intervenir |
| Inspección de símbolos | No implementada como herramienta especializada | Baja | No expone relaciones ni contexto de ejecución |
| Análisis de impacto | No implementado | Baja | No calcula dependencias transitivas ni pruebas afectadas |
| Perfil arquitectónico | No implementado como subsistema | Baja | No representa capas, límites ni frameworks detectados |
| Patrones arquitectónicos | No implementados como registro operativo | Baja | No hay reglas reutilizables ligadas a evidencia y vigencia |
| Revisión de diffs | No implementada | Baja | No existe una verificación estructural posterior al cambio |
| Evidencia entre agentes | Parcial | Baja-media | No hay un paquete verificable de revisión y handoff |
| Telemetría de uso | Parcialmente implementada | Media | Mide servicio y volumen, no la eficacia de las herramientas cognitivas |
| Evaluación de recuperación | Pruebas de comportamiento existentes | Media-baja | Falta un benchmark semántico con consultas y respuestas esperadas |

Las valoraciones son un diagnóstico de diseño, no resultados de un benchmark formal.

---

## 2. Falencias verificadas en la implementación actual

### 2.1 El Code Graph registra declaraciones, pero no relaciones de ejecución

`crates/engine/src/codegraph.rs` extrae clases, funciones, métodos, interfaces, tipos, propiedades, constantes y otros símbolos. También registra imports como referencias diferidas.

La migración `005_code_graph.sql` contiene:

- `mq_files`: archivos indexados, hash, lenguaje y estado de deriva.
- `mq_code_symbols`: declaraciones y sus ubicaciones.
- `mq_unresolved_refs`: imports y referencias pendientes.

El parser registra el especificador de importación y su primer binding, pero no construye todavía un conjunto persistente de relaciones `CALLS`, `IMPLEMENTS`, `EXTENDS`, `BINDS_TO` o `TESTS`.

**Consecuencia:** el sistema sabe qué declaraciones existen y dónde están, pero no puede reconstruir una cadena fiable de invocación o dependencia entre ellas.

### 2.2 La resolución de imports está modelada, pero no completada

`mq_unresolved_refs` contempla estados `pending`, `failed` y `resolved`, además de intentos y fecha de último intento. Sin embargo, los paquetes de lenguaje vuelven a crear las referencias como `pending`; no se encontró una fase general que las resuelva contra archivos, módulos y símbolos del scope.

**Consecuencia:** se conserva la pregunta de resolución, pero no se obtiene todavía el mapa de dependencias que permitiría navegar por los imports.

### 2.3 La herramienta de código ofrece un listado limitado

La herramienta `quipu_code_map` utiliza el endpoint `/graph/query?kind=code`. La rama `code_map_listing` de `crates/daemon/src/api.rs` exige un prefijo de ruta y devuelve símbolos ordenados por ruta, línea y nombre.

El propio endpoint indica que la búsqueda por nombre de símbolo no está implementada. Aunque el contrato de la herramienta expone un parámetro `query`, esa rama de la API no lo utiliza como búsqueda de símbolos.

**Consecuencia:** la interfaz no permite una consulta de código verdaderamente orientada por símbolo o intención. El agente debe conocer la ruta antes de poder obtener el mapa.

### 2.4 No hay una operación que recomiende dónde implementar una tarea

No existe una herramienta especializada equivalente a una guía que combine intención, símbolos, imports, contratos, archivos modificados, documentación, pruebas y patrones registrados para recomendar los módulos más pertinentes.

**Consecuencia:** el agente debe deducir por sí mismo dónde implementar algo y puede explorar demasiados archivos o crear abstracciones duplicadas.

### 2.5 No hay inspección de callers, callees e implementaciones

El Code Graph almacena firmas y rangos de líneas, pero no ofrece una consulta especializada para inspeccionar un símbolo y presentar:

- Su firma y ubicación.
- Quién lo invoca.
- Qué invoca.
- Qué interfaz o contrato implementa.
- Qué pruebas lo ejercitan.
- Qué evidencia respalda cada relación.

**Consecuencia:** una declaración aislada no basta para entender el papel real de una función dentro del sistema.

### 2.6 No hay cálculo de impacto

No se encontró una consulta que calcule callers directos y transitivos, archivos potencialmente afectados, contratos afectados o pruebas relacionadas.

**Consecuencia:** antes de modificar código, el agente no puede producir un mapa explícito de consecuencias y riesgos.

### 2.7 No existe un perfil arquitectónico operativo

Mnemora mantiene hechos y relaciones que pueden describir decisiones, pero no tiene un subsistema que inspeccione manifiestos, carpetas, configuración y símbolos para construir un perfil versionado de:

- Arquitecturas y frameworks presentes.
- Capas y límites probables.
- Proyectos y módulos de un monorepo.
- Convenciones de rutas, dependencias e interfaces.
- Contratos arquitectónicos explícitos.

**Consecuencia:** las reglas de arquitectura no forman todavía parte del flujo de navegación y verificación del código.

### 2.8 No hay un registro tipado de patrones reutilizables

El Knowledge Graph puede almacenar decisiones, hechos y relaciones, pero no hay una entidad especializada para registrar una regla de reutilización con entrada de referencia, archivos relacionados, estado confirmado, hashes de evidencia y condición de obsolescencia.

**Consecuencia:** el agente puede conocer que una decisión existe, pero no dispone de un mecanismo directo para reutilizarla cuando propone una implementación o revisa una modificación.

### 2.9 No hay una revisión automática y acotada del diff

No existe una herramienta que tome el estado staged, unstaged y los archivos nuevos del worktree, identifique los símbolos modificados y los relacione con callers, contratos, límites arquitectónicos y pruebas.

**Consecuencia:** la verificación se apoya principalmente en el agente y en la ejecución de tests, sin una revisión estructural complementaria.

### 2.10 Los worktrees comparten identidad de proyecto, pero el Code Graph no aísla snapshots

El resolver de `crates/engine/src/scope.rs` hace que los worktrees de un mismo repositorio compartan el scope canónico. Esto es correcto para compartir conocimiento del proyecto.

Sin embargo, `mq_files` tiene identidad única `(scope_id, path)`. Dos worktrees pueden tener el mismo path relativo y contenidos distintos. Si ambos sincronizan en el mismo scope, el registro del archivo y sus símbolos pueden representar el último snapshot escrito, no necesariamente el worktree desde el que consulta el agente.

**Consecuencia:** el Knowledge Graph debe seguir siendo compartido por proyecto, pero el Code Graph necesita una identidad adicional de checkout/worktree/revisión.

Esta es una cuestión de consistencia que debe resolverse antes de paralelizar el trabajo entre agentes en worktrees diferentes.

### 2.11 No existe un paquete de evidencia verificable para handoffs

Mnemora posee procedencia de hechos y referencias a código, pero no un contrato compacto que transporte de un agente a otro la revisión Git, archivo, símbolo, rango y hash del contenido revisado.

**Consecuencia:** una recomendación o hallazgo puede transferirse como texto sin demostrar que la evidencia sigue vigente en el worktree receptor.

### 2.12 Las métricas no miden todavía el valor cognitivo

Mnemora registra métricas de operaciones y contadores de llamadas y bytes servidos por endpoint. Esto permite observar el daemon y su consumo.

Falta una telemetría por herramienta que permita saber, por ejemplo, si una guía fue parcial, qué modo de indexación usó, cuánto tardó el motor, si hubo cache hit, qué rol de agente la invocó y cuántos bytes entregó.

Tampoco existe un conjunto de tareas de ingeniería con respuestas esperadas para medir si las recomendaciones llevan al agente al código correcto.

**Consecuencia:** podemos saber cuánto se usa Mnemora, pero todavía no medir con suficiente precisión cuánto mejora la ingeniería realizada con Mnemora.

---

## 3. Mejoras propuestas

Las mejoras se presentan como capacidades propias que debe desarrollar Mnemora-Quipu. Cada una incluye el valor, la falencia actual, el diseño y los criterios de aceptación.

### Mejora 1. Completar la resolución de imports y referencias

**Objetivo:** convertir `mq_unresolved_refs` en una fase real de construcción de dependencias.

**Qué debe hacer**

- Resolver imports relativos, alias declarados en configuración y módulos de workspace.
- Diferenciar dependencias locales, paquetes externos, módulos virtuales y referencias no resueltas.
- Resolver primero el archivo o módulo y después el símbolo importado cuando exista evidencia suficiente.
- Mantener explícitos los casos ambiguos; no escoger una definición arbitrariamente.
- Reintentar únicamente cuando cambie el archivo de origen, el destino candidato, la configuración de aliases o el inventario relevante.
- Registrar la evidencia y las razones de resolución o fallo.

**Diseño propuesto**

Introducir un servicio `ReferenceResolver` en el engine. La resolución se ejecuta fuera de la transacción de escritura; la persistencia de resultados se aplica en una transacción breve. Cada referencia conserva `pending`, `resolved`, `external`, `ambiguous` o `failed` —la ampliación de estados requiere una migración compatible—, intentos, evidencia y revisión del archivo de origen.

**Falencia que corrige:** los imports se guardan, pero no se convierten en relaciones utilizables.

**Criterios de aceptación**

- Los imports relativos del corpus de prueba se resuelven al destino correcto.
- Los alias configurados se resuelven de forma determinista.
- Los paquetes externos no se clasifican como fallos internos.
- Los destinos ambiguos quedan explícitamente pendientes de resolución.
- Un cambio de configuración invalida solo las resoluciones afectadas.
- Un segundo sync sin cambios no vuelve a procesar referencias ya verificadas.

### Mejora 2. Construir un grafo de llamadas y relaciones semánticas

**Objetivo:** pasar de un índice de declaraciones a un mapa de relaciones entre operaciones.

**Relaciones iniciales**

- `CALLS`: una función invoca otra.
- `IMPORTS`: un archivo importa un módulo o binding.
- `IMPLEMENTS`: una clase o tipo implementa una interfaz/trait/contrato.
- `EXTENDS`: una clase hereda de otra.
- `REFERENCES`: un símbolo referencia una constante, tipo o propiedad.
- `TESTS`: una prueba ejercita un símbolo o comportamiento.
- `BINDS_TO`: una vista, ruta o binding apunta a un handler, comando o propiedad.
- `DEFINES_ROUTE` / `HANDLES_ROUTE`: una declaración registra o atiende una ruta HTTP cuando el framework permite demostrarlo.

**Diseño propuesto**

Crear una representación de relaciones de código independiente del `mq_edges` del Knowledge Graph. Puede utilizar tablas como `mq_code_edges` y `mq_code_sites`:

- `mq_code_edges`: origen, destino, tipo, estado de resolución y nivel de evidencia.
- `mq_code_sites`: archivo, rango de líneas, expresión o sitio de llamada que respalda la relación.
- Hashes del contenido de los archivos de origen y destino.
- Revisión/snapshot del checkout en el que se observó la relación.

No se deben confundir relaciones demostradas estáticamente con inferencias por nombre o convención. Las relaciones deben distinguir `resolved`, `inferred`, `ambiguous` y `unresolved`.

**Falencia que corrige:** no existe un call graph persistente ni una representación de relaciones de ejecución.

**Criterios de aceptación**

- Las llamadas directas soportadas por cada parser generan relaciones con líneas de evidencia.
- Los métodos con sobrecargas y nombres duplicados no se asignan sin resolver el contexto.
- Las llamadas dinámicas o reflexivas se etiquetan como no resueltas/inferidas, no como certezas.
- El borrado o cambio de una función invalida las relaciones dependientes.
- Los recorridos tienen límites de profundidad, filas y tiempo.

### Mejora 3. Incorporar `quipu_code_guide`: guía de dónde implementar

**Objetivo:** permitir que el agente describa una tarea y reciba los módulos, símbolos y pruebas más relevantes antes de empezar a modificar archivos.

**Ejemplo de consulta**

> “Agregar expiración de sesión y revocación de refresh tokens”.

La herramienta debería recomendar, con evidencia:

- Módulo de autenticación existente.
- Servicio que gestiona las sesiones.
- Modelo o contrato de tokens.
- Middleware relacionado.
- Pruebas asociadas.
- Decisiones y patrones arquitectónicos vigentes.
- Archivos que conviene leer primero.

**Señales de ranking**

1. Coincidencias exactas de símbolos, rutas, métodos y literales.
2. Símbolos exportados y operaciones invocadas por módulos candidatos.
3. Relaciones de llamadas e imports resueltos.
4. Contratos, interfaces y patrones confirmados.
5. Tests relacionados.
6. Cambios recientes del worktree.
7. Historial de co-cambios, como señal secundaria.
8. Documentación y decisiones vigentes relacionadas.

Las señales históricas nunca deben presentarse como dependencias semánticas. Un co-cambio indica asociación histórica, no que un archivo invoque a otro.

**Diseño propuesto**

Crear `query_guide.rs` o un módulo equivalente dentro de `engine`, con una API de consulta específica. El daemon expone `/code/guide` y la extensión añade `quipu_code_guide`.

La respuesta debe ser compacta: recomendación, razón, evidencia, confianza cualitativa y coordenadas para una segunda lectura. Mantener la política de divulgación progresiva y el presupuesto de bytes de Mnemora.

**Falencia que corrige:** hoy el agente necesita conocer una ruta para obtener un mapa y no recibe una recomendación de dónde implementar.

**Criterios de aceptación**

- Las consultas exactas encuentran el símbolo correcto.
- Las consultas en español e inglés recuperan los mismos módulos pertinentes cuando describen la misma tarea.
- La guía diferencia coincidencia literal, relación estática, patrón confirmado e inferencia.
- No recomienda crear un archivo nuevo cuando existe una implementación claramente reutilizable.
- Los resultados se validan con un corpus de tareas y rutas esperadas.

### Mejora 4. Incorporar `quipu_code_inspect`: inspección de símbolos

**Objetivo:** ofrecer una vista de una función o tipo que muestre su rol dentro del programa, no solo su declaración.

**Contenido de la inspección**

- Nombre cualificado, tipo, firma y rango de líneas.
- Archivo y snapshot de código.
- Callers directos y callees directos.
- Dependencias transitivas acotadas por profundidad.
- Interfaces, implementaciones y contratos relacionados.
- Tests vinculados y evidencia de esa vinculación.
- Imports y módulos relevantes.
- Estado de vigencia de cada relación.
- Ambigüedades y razones de cobertura parcial.

**Diseño propuesto**

Crear `query_inspect.rs` y endpoint `/code/inspect`. La búsqueda por nombre debe aceptar nombre exacto, cualificado o identificador; si hay varias definiciones, devolver alternativas y pedir una coordenada o módulo para desambiguar.

**Falencia que corrige:** no hay una operación unificada para consultar firma, relaciones, implementaciones y pruebas de un símbolo.

**Criterios de aceptación**

- La inspección de un símbolo único devuelve definición y relaciones ordenadas por evidencia.
- Los duplicados se presentan como alternativas, no se mezclan.
- La profundidad nunca excede el límite solicitado/configurado.
- Las relaciones no verificadas llevan una etiqueta explícita.
- Cada lectura cumple los límites de bytes y filas.

### Mejora 5. Incorporar `quipu_code_impact`: análisis de impacto

**Objetivo:** estimar qué componentes deben revisarse cuando se modifica un símbolo, tipo, archivo o contrato.

**Resultado esperado**

- Callers directos.
- Callers transitivos.
- Archivos dependientes.
- Interfaces o contratos que pueden cambiar.
- Pruebas directamente relacionadas.
- Pruebas candidatas por convención.
- Patrones arquitectónicos afectados.
- Relaciones ambiguas o faltantes.
- Indicador `partial` con causas explícitas.

**Diseño propuesto**

Crear una consulta acotada sobre `mq_code_edges`. La exploración utiliza BFS o una estrategia equivalente, con límites por profundidad, número de nodos y presupuesto de tiempo. Las pruebas identificadas por una relación estática `TESTS` deben distinguirse de las sugeridas solo por nombre o ubicación.

**Falencia que corrige:** el sistema no puede calcular el radio de impacto ni señalar qué pruebas deberían comprobar el cambio.

**Criterios de aceptación**

- Un cambio a un símbolo conocido identifica sus callers estáticos directos.
- Las rutas transitivas son reproducibles y no incluyen ciclos repetidos.
- El análisis diferencia impacto demostrado de candidatos heurísticos.
- Si se excede un límite, el resultado se marca como parcial y enumera qué quedó fuera.
- Las pruebas recomendadas pueden rastrearse hasta una relación o regla explícita.

### Mejora 6. Construir un perfil arquitectónico del repositorio

**Objetivo:** que Mnemora conozca la estructura y las convenciones reales de cada proyecto.

**Elementos del perfil**

- Lenguajes y versiones detectadas.
- Manifiestos, paquetes y dependencias.
- Frameworks y convenciones de rutas.
- Proyectos y workspaces de un monorepo.
- Capas y carpetas relevantes.
- Alias de módulos y rutas de importación.
- Límites entre dominio, aplicación, infraestructura, persistencia, adaptadores y presentación.
- Contratos o reglas declaradas por el equipo.

**Diseño propuesto**

Crear un `ArchitectureProfiler` que use datos de manifiestos y configuración, estructura de directorios y señales del Code Graph. El perfil se versiona por snapshot y su fingerprint cambia cuando cambia el inventario o los manifiestos.

Es esencial separar:

- **Declarado:** regla o límite aprobado por el equipo.
- **Detectado:** señal comprobable del repositorio.
- **Inferido:** hipótesis derivada de nombres, carpetas o dependencias.

Una inferencia nunca debe convertirse automáticamente en una regla bloqueante.

**Falencia que corrige:** Mnemora no tiene una representación explícita y actualizable de la arquitectura del repositorio.

**Criterios de aceptación**

- El mismo snapshot produce el mismo perfil.
- Un cambio de manifiesto invalida el perfil correspondiente.
- Las reglas declaradas se mantienen separadas de las inferidas.
- Los perfiles pueden consultarse por proyecto o módulo.
- La detección no requiere llamar a un LLM ni modificar código.

### Mejora 7. Registrar patrones arquitectónicos confirmados

**Objetivo:** conservar reglas de reutilización que ayuden a implementar de manera coherente.

**Ejemplos**

- “Los casos de uso acceden a persistencia mediante puertos”.
- “Los endpoints no deben invocar directamente el repositorio”.
- “Los eventos de dominio se publican desde el servicio de aplicación”.
- “Reutilizar el componente de autorización existente”.

**Modelo propuesto**

Crear una tabla operacional `mq_code_patterns` con:

- ID y versión.
- Dominio o módulo.
- Archivo/símbolo de entrada.
- Guía o regla concisa.
- Archivos relacionados.
- Evidencias y hashes.
- Estado `candidate`, `confirmed`, `stale` o `retired`.
- Fecha de confirmación y responsable/veredicto.
- Razón de obsolescencia.

La información también puede vincularse al Knowledge Graph mediante la API de puente existente; no se debe escribir una relación de puente por una ruta paralela a `quipu_link`.

**Falencia que corrige:** hay decisiones y hechos generales, pero no un catálogo que el Code Guide y el Diff Guard puedan utilizar directamente.

**Criterios de aceptación**

- Solo una regla confirmada puede aparecer como instrucción normativa.
- Una regla candidata aparece como sugerencia, nunca como obligación.
- Si desaparece o cambia su archivo de evidencia, pasa a revisión por obsolescencia.
- La confirmación y el retiro quedan auditados.
- El ranking de guía favorece patrones confirmados y vigentes.

### Mejora 8. Incorporar `quipu_guard_diff`: revisión estructural del cambio

**Objetivo:** revisar un diff y detectar riesgos arquitectónicos y de dependencias antes de concluir una tarea.

**Entradas**

- Cambios staged.
- Cambios unstaged.
- Archivos fuente nuevos no ignorados.
- Estado de HEAD, rama y worktree.
- Patrones y límites arquitectónicos confirmados.

**Revisiones**

- Cambios de contratos públicos.
- Nuevas dependencias que cruzan límites prohibidos.
- Duplicación probable de una abstracción existente.
- Cambios a símbolos con callers relevantes.
- Pruebas afectadas o ausentes.
- Patrones que quedaron obsoletos.
- Referencias cuya evidencia quedó invalidada.

**Diseño propuesto**

Crear `diff_guard.rs` y endpoint `/code/guard-diff`. El guard no ejecuta tests ni sustituye al runner de verificación. Devuelve hallazgos, evidencia y un estado de cobertura. Debe informar `partial` si Git, archivos, parsing o análisis se interrumpieron.

La revisión debe ser de solo lectura. No debe corregir el código ni bloquear automáticamente el trabajo en la primera versión.

**Falencia que corrige:** no hay una revisión automatizada que conecte las modificaciones reales con el grafo, los límites y las pruebas.

**Criterios de aceptación**

- Detecta correctamente archivos modificados, staged, unstaged y nuevos.
- No analiza rutas fuera del worktree real.
- No toma rangos staged como si fueran coordenadas actuales si staged y unstaged se solapan.
- Los hallazgos incluyen la regla y la evidencia que los justifican.
- Un resultado parcial nunca se comunica como revisión completa.
- Ejecutar el guard no modifica el repositorio ni la base de datos de conocimiento.

### Mejora 9. Asociar pruebas con unidades de código

**Objetivo:** pasar de sugerir tests por nombres parecidos a construir relaciones verificables entre comportamiento y pruebas.

**Fuentes de asociación**

- Llamadas estáticas desde funciones de test.
- Imports y bindings.
- Convenciones de nombres y carpetas.
- Anotaciones del framework de pruebas.
- Helpers de test y suites.
- Contratos y rutas verificadas.

**Diseño propuesto**

Crear relaciones `TESTS` con niveles de evidencia. Ejemplo:

- `verified_call`: el test invoca directamente el símbolo.
- `verified_route`: el test solicita una ruta atendida por el handler identificado.
- `suite_context`: el test está dentro de una suite relacionada.
- `name_candidate`: solo coincide por convención.

La interfaz debe decir “prueba vinculada” cuando existe evidencia y “prueba candidata” cuando solo hay heurística.

**Falencia que corrige:** no hay una capa persistente para mostrar qué pruebas ejercitan una función o contrato.

**Criterios de aceptación**

- Se conservan las líneas que respaldan la asociación.
- Los falsos positivos por nombre no aparecen como prueba verificada.
- Cambios en el test o en el código invalidan la relación.
- `quipu_code_impact` y `quipu_guard_diff` reutilizan el mismo modelo de relaciones.

### Mejora 10. Incorporar cápsulas de evidencia para colaboración entre agentes

**Objetivo:** transferir hallazgos técnicos entre agentes sin depender de texto no verificable.

**Contrato propuesto: `MQ-EVIDENCE/1`**

Campos mínimos:

- `project_id` y `worktree_id`.
- `head_revision` y estado dirty.
- Archivo relativo y símbolo cualificado.
- Rango de líneas.
- Rol de la evidencia: `source`, `related-test`, `caller`, `contract` o `pattern`.
- Hash SHA-256 del archivo o fragmento normalizado.
- Snapshot en el que se calculó.
- Presupuesto de tamaño y estado de cobertura.

**Comportamiento del receptor**

1. Valida versión y estructura del paquete.
2. Verifica que la ruta esté dentro del worktree.
3. Comprueba HEAD y hashes.
4. Confirma que el rango siga siendo válido.
5. Si cambió la evidencia, solicita relectura y no la presenta como vigente.

El paquete no debe incluir secretos ni copiar grandes segmentos de código. Debe transmitir referencias y permitir recuperar el contenido actual.

**Falencia que corrige:** Mnemora tiene procedencia, pero no una unidad de evidencia transportable y verificable entre agentes.

**Criterios de aceptación**

- Un paquete válido se verifica contra el worktree receptor.
- Un HEAD distinto no se acepta silenciosamente.
- Un hash distinto obliga a revalidar.
- Rutas fuera del repositorio se rechazan.
- El tamaño está limitado y el paquete no incluye contenido arbitrario.

### Mejora 11. Separar scope de conocimiento y snapshot de código

**Objetivo:** evitar que diferentes worktrees del mismo repositorio sobrescriban la representación de código de los demás.

**Principio**

- El **scope de proyecto** sigue compartiendo decisiones, hechos y experiencias del proyecto.
- El **snapshot de código** identifica un checkout concreto y una revisión determinada.
- Cada agente consulta el Code Graph del worktree que está usando.

**Modelo propuesto**

Añadir entidades como:

- `mq_repositories`: identidad canónica del repositorio.
- `mq_worktrees`: ruta real, identificador estable del worktree y estado.
- `mq_code_snapshots`: `HEAD`, rama, dirty fingerprint, fecha y versión del indexador.

Las tablas de archivos, símbolos, imports y relaciones de código deben poder apuntar a `snapshot_id`. La clave lógica deja de ser únicamente `(scope_id, path)` y pasa a incluir el snapshot.

Los hechos del Knowledge Graph pueden enlazarse a símbolos de un snapshot mediante evidencia versionada. Si el código cambia, la evidencia se marca como desactualizada, sin borrar automáticamente el hecho.

**Falencia que corrige:** el resolver de scope comparte identidad entre worktrees, pero el Code Graph actual identifica archivos por scope y path. Eso puede mezclar snapshots distintos.

**Criterios de aceptación**

- Dos worktrees con el mismo path relativo y contenido diferente conservan dos snapshots.
- Un agente no recibe símbolos de otro worktree por defecto.
- El conocimiento compartido por proyecto sigue siendo accesible según las reglas de scope.
- Un cambio de HEAD o de contenido invalida solo la evidencia dependiente.
- Se puede limpiar un snapshot sin eliminar memoria del proyecto.

### Mejora 12. Indexación adaptativa y selectiva para repositorios grandes

**Objetivo:** reducir tiempo y coste de análisis sin sacrificar integridad ni presentar una vista incompleta como si fuera total.

**Modos propuestos**

1. **Full incremental:** sincroniza todos los archivos soportados y mantiene la vista estructural completa.
2. **JIT por tarea:** indexa candidatos relevantes para una consulta y sigue imports locales de forma limitada.
3. **Inspección dirigida:** indexa o actualiza el archivo y sus dependencias necesarias para resolver un símbolo.
4. **Reconciliación:** detecta deriva, archivos desaparecidos y referencias pendientes sin volver a analizar todo el repositorio.

El modo JIT debe ser un complemento de la indexación completa, no su reemplazo. Toda respuesta deberá indicar el modo, inventario cubierto y si hay evidencia parcial.

**Diseño propuesto**

- Reutilizar el hash y la detección de deriva existentes.
- Clasificar candidatos con el índice disponible, inventario de paths, manifiestos y cambios recientes.
- Seguir imports uno o pocos saltos cuando la consulta lo justifique.
- Promover resultados JIT al índice persistente solo después de verificar sus hashes.
- Establecer presupuestos de archivos, bytes, profundidad y tiempo.

**Falencia que corrige:** el modelo actual está orientado a sincronizar el scope y luego consultar un listado por ruta; no hay un modo de descubrimiento por tarea que seleccione y analice solo lo relevante.

**Criterios de aceptación**

- En repositorios grandes, JIT termina dentro de un presupuesto definido.
- El resultado especifica `full` o `partial/JIT` y sus límites.
- Un resultado no indexado no se presenta como inexistente.
- La repetición de la misma consulta con el mismo snapshot produce resultados reproducibles.
- El modo completo mantiene la reconciliación integral.

### Mejora 13. Añadir adaptadores semánticos de frameworks y configuraciones

**Objetivo:** ir más allá de reconocer declaraciones genéricas cuando el framework agrega relaciones importantes.

**Adaptadores prioritarios según el repositorio**

- Resolución de aliases de TypeScript y configuración de monorepo.
- Rutas HTTP y vínculo entre ruta, handler y middleware.
- Frameworks de UI: componentes, bindings, props, eventos y handlers.
- Frameworks .NET: proyectos, referencias, DI, interfaces y bindings cuando proceda.
- Frameworks de pruebas: suites, test cases, fixtures y helpers.

No se debe implementar soporte a decenas de frameworks antes de medir cuáles existen en los proyectos objetivo. Cada adaptador debe aportar relaciones verificables y un conjunto propio de pruebas.

**Falencia que corrige:** el Code Graph es multi-lenguaje a nivel de declaraciones, pero no cubre todavía suficiente semántica específica de frameworks, rutas, bindings y configuración.

**Criterios de aceptación**

- El adaptador identifica su framework solo con evidencia de manifiestos/configuración/código.
- Los virtual modules o aliases dinámicos se etiquetan como no resueltos.
- No se infieren bindings en runtime que el análisis estático no puede demostrar.
- Cada adaptador mantiene fixtures positivos, negativos y ambiguos.

### Mejora 14. Incorporar historial estructural y co-cambios como señal secundaria

**Objetivo:** utilizar la evolución histórica del repositorio para descubrir archivos que suelen cambiar juntos y patrones de mantenimiento.

**Qué debe extraerse**

- Archivos que aparecen juntos en varios commits.
- Símbolos que suelen modificarse en la misma tarea.
- Cambios repetidos en contratos y pruebas.
- Frecuencia de mantenimiento y cambios recientes.

**Regla crítica**

El co-cambio es una señal estadística, no una relación semántica. Nunca debe convertirse en `CALLS`, `IMPORTS` o `IMPLEMENTS`.

**Diseño propuesto**

Crear un índice histórico acotado por número de commits y tamaño de cambio. Ignorar commits de formato masivo, lockfiles y cambios generados. Exponer la señal por separado en `quipu_code_guide` y `quipu_code_impact`.

**Falencia que corrige:** Mnemora conserva metadatos Git básicos, pero no utiliza sistemáticamente co-cambios para orientar la navegación.

**Criterios de aceptación**

- Los cambios masivos no contaminan las relaciones históricas.
- La señal incluye cantidad de co-ocurrencias y ventana observada.
- La guía no eleva un co-cambio por encima de una llamada o import resuelto.
- El índice histórico puede reconstruirse y tiene límites claros.

### Mejora 15. Telemetría por herramienta y rol de agente

**Objetivo:** medir el comportamiento real del subsistema de inteligencia de código.

**Datos operativos recomendados**

- Identificador de sesión y llamada.
- Rol del agente: orquestador, implementador, revisor, investigador, test runner u otro.
- Tool ejecutada.
- Proyecto, worktree y snapshot.
- Modo full/JIT y cache hit.
- Tiempo de cola, arranque, análisis y respuesta.
- Archivos/símbolos consultados e indexados.
- Bytes y coste estimado de tokens entregados.
- `partial`, razón de degradación y error.
- Resultado posterior, cuando pueda asociarse de forma fiable: tests ejecutados, tests fallidos y tarea terminada.

**Privacidad**

La telemetría debe evitar guardar prompts completos, fragmentos de código o mensajes de excepción que puedan contener secretos. Debe poder desactivarse o limitarse por configuración.

**Falencia que corrige:** los contadores actuales miden llamadas y bytes, y las métricas agregan tiempos por operación; no describen con detalle el uso y la eficacia de cada herramienta por rol.

**Criterios de aceptación**

- Cada herramienta registra una observación con campos definidos.
- Un fallo de telemetría nunca hace fallar la consulta.
- Los datos sensibles no se escriben en logs.
- Los percentiles se calculan por herramienta y modo.
- Se puede reconstruir qué herramientas fueron realmente usadas, sin inferir uso por mera disponibilidad.

### Mejora 16. Crear un benchmark de recuperación y tareas de ingeniería

**Objetivo:** demostrar que las mejoras aumentan la calidad y no solo el número de relaciones almacenadas.

**Corpus de evaluación**

- Consultas exactas por símbolo.
- Consultas abiertas por funcionalidad.
- Consultas en español e inglés.
- Solicitudes que usan términos del negocio y nombres técnicos distintos.
- Consultas de rutas HTTP.
- Consultas de pruebas.
- Consultas de arquitectura y límites.
- Casos ambiguos en los que la respuesta correcta debe reconocer incertidumbre.

Cada caso necesita un conjunto de archivos, símbolos, tests y relaciones esperadas (gold set), con revisión humana.

**Métricas**

- `Recall@K`: cuántos elementos relevantes se recuperan.
- `Hit@1` y `Hit@3`: si el primer o los tres primeros resultados incluyen el objetivo.
- `MRR`: posición media recíproca del primer objetivo correcto.
- Precisión de callers, callees e impacto.
- Exactitud de asociación entre símbolos y tests.
- Latencia p50/p95.
- Bytes y tokens entregados.
- Porcentaje de resultados parciales.
- Tasa de falsos positivos y falsos negativos del Diff Guard.
- Resultado de las pruebas después de aplicar una recomendación.

**Experimentos de ablación**

Comparar versiones con y sin:

- Grafo de llamadas.
- Resolución de imports.
- Patrones confirmados.
- Co-cambios históricos.
- Guía de arquitectura.
- Indexación JIT.

Esto permite saber qué señal aporta valor, cuál añade coste y cuál degrada el ranking.

**Falencia que corrige:** las pruebas actuales verifican contratos, persistencia y comportamiento del motor, pero no existe aún una evaluación objetiva de si el Code Graph lleva al agente al archivo correcto o reduce el coste de completar tareas.

**Criterios de aceptación**

- El corpus y sus hashes quedan congelados por versión.
- Se mide una línea base antes de cada optimización.
- Las mejoras no degradan consultas exactas ya resueltas.
- La puntuación se desglosa por idioma, tipo de consulta y tamaño del repositorio.
- No se publican afirmaciones de ahorro de tokens sin medir una comparación real.

### Mejora 17. Conectar la inteligencia de código con el Event Store y el aprendizaje

**Objetivo:** que una tarea no termine cuando se guarda un hecho; que deje una experiencia útil y verificable.

**Trayectoria mínima**

1. Solicitud del usuario.
2. Plan y archivos seleccionados.
3. Consultas de memoria y Code Intelligence.
4. Símbolos y dependencias inspeccionados.
5. Cambios realizados.
6. Diff analizado.
7. Tests ejecutados y resultados.
8. Correcciones y reintentos.
9. Resultado final y feedback.

**Aprendizajes derivados**

- Qué ruta de navegación fue útil.
- Qué patrones evitaron duplicación.
- Qué dependencias se pasaron por alto.
- Qué prueba detectó el problema.
- Qué recuperación corrigió un error.
- Qué tipo de evidencia ayudó a un rol de agente.

Los eventos crudos se conservan como historia; las experiencias resumidas son objetos derivados, con procedencia y validación. El motor adaptativo puede proponer cambios de ranking o estrategia, pero no debe alterar hechos validados sin revisión.

**Falencia que corrige:** el diseño actual prioriza captura curada y no pretende capturar automáticamente el tráfico bruto de agentes. Todavía falta la capa que agrupe eventos seleccionados en trayectorias y evalúe el resultado de una tarea completa.

**Criterios de aceptación**

- Una tarea completada puede reconstruirse desde sus eventos relevantes.
- Las referencias a commits, archivos y pruebas son verificables.
- Las experiencias distinguen evidencia observada, inferencia y feedback del usuario.
- El aprendizaje se valida con una mejora de métrica, no con una reflexión generada.
- Un modelo o política puede revertirse a una versión anterior.

---

## 4. Aportes que deben convertirse en principios de diseño

Estas capacidades no deben añadirse como herramientas aisladas. Deben convertirse en reglas transversales del sistema.

### 4.1 Toda recomendación debe tener evidencia

Una guía no debe decir simplemente “modifica este archivo”. Debe indicar qué símbolo, relación, patrón, test o señal la justifica.

### 4.2 La incertidumbre debe ser visible

Las relaciones dinámicas, ambiguas, heurísticas o incompletas deben etiquetarse. Es mejor un resultado parcial honesto que una dependencia inventada.

### 4.3 La inteligencia debe respetar el worktree

La memoria conceptual puede ser compartida por proyecto; el índice de código tiene que corresponder al checkout real del agente.

### 4.4 Los patrones deben tener vigencia

Una regla confirmada no es eterna. Si cambian los archivos o contratos que la justifican, debe pasar a revisión.

### 4.5 Las consultas deben ser progresivas y acotadas

La primera respuesta debe orientar. La segunda debe abrir detalle. No se deben volcar repositorios o grandes fragmentos de código al contexto del agente.

### 4.6 La revisión estructural complementa, no reemplaza, las pruebas

El Diff Guard encuentra riesgos y pruebas candidatas. El runner ejecuta las pruebas y determina si pasan. Ninguna de estas capas debe fingir que realiza el trabajo de la otra.

### 4.7 Las métricas deben medir valor, no actividad

El número de llamadas no prueba utilidad. La evaluación debe conectar recuperación, decisiones, cambios, pruebas y resultado de la tarea.

### 4.8 La memoria derivada debe ser reproducible

Los grafos y experiencias pueden reconstruirse a partir de eventos, archivos y evidencias versionadas. Una consolidación no debe destruir el registro histórico.

---

## 5. Arquitectura objetivo

La arquitectura propuesta mantiene el núcleo local Rust y la base SQLite propia.

```mermaid
flowchart TD
    A[Pi / MCP / agentes] --> B[Cognitive Router]
    B --> C[Memory Intelligence]
    B --> D[Code Intelligence]
    B --> E[Document Intelligence]
    B --> F[User Intelligence]

    C --> G[Knowledge Graph]
    D --> H[Code Graph por snapshot]
    E --> I[Document Knowledge]
    F --> J[User Model]

    G --> K[Cross-Graph Evidence Layer]
    H --> K
    I --> K
    J --> K

    K --> L[Event Store]
    L --> M[Experience Builder]
    M --> N[Adaptive Learning Engine]
    N --> B

    O[SQLite / mnemora.db] --- G
    O --- H
    O --- I
    O --- J
    O --- L
    O --- M
    O --- N
```

### Separaciones que deben mantenerse

- **Knowledge Graph:** hechos, decisiones, entidades, relaciones, evidencias y temporalidad.
- **Code Graph:** archivos, símbolos, llamadas, imports, contratos, pruebas y relaciones del código, aislados por snapshot.
- **Architecture Profile / Patterns:** convenciones detectadas y reglas confirmadas, con vigencia.
- **Event Store:** registro histórico inmutable de eventos relevantes de desarrollo.
- **Experience Layer:** resúmenes y estrategias derivados de trayectorias.
- **Cross-Graph Evidence Layer:** enlaces tipados y verificables entre conocimiento, código, documentos y experiencias.
- **Adaptive Learning Engine:** ranking y selección de estrategias evaluados con resultados reales.

No crear una base de datos independiente por cada módulo. La separación es de propiedad de datos, tablas, contratos y APIs dentro de `mnemora.db`.

---

## 6. Contrato de herramientas propuesto

Las nuevas capacidades se exponen como herramientas pequeñas y explícitas. No conviene crear una única herramienta que intente resolver todo.

| Herramienta | Responsabilidad | Entrada mínima | Resultado |
|---|---|---|---|
| `quipu_code_guide` | Recomendar dónde intervenir | `intent`, `scope`, `worktree` | Módulos, símbolos, razones y evidencia |
| `quipu_code_inspect` | Inspeccionar un símbolo | `symbol`, `depth` | Firma, callers, callees, contratos y tests |
| `quipu_code_impact` | Calcular impacto | `target` | Dependencias, archivos y pruebas afectadas |
| `quipu_code_guard_diff` | Revisar cambios | `worktree`, presupuesto | Riesgos, límites, patrones y cobertura |
| `quipu_code_pattern` | Consultar/registrar patrones | `action`, `pattern_id` o definición | Candidatos, confirmados u obsoletos |
| `quipu_code_evidence` | Empaquetar/verificar evidencia | `action`, `evidence` | Cápsula verificada o razones de rechazo |
| `quipu_code_status` | Estado del índice | `worktree`, `snapshot` | Cobertura, versión, deriva, parciales y latencia |

Las nuevas herramientas deben respetar:

- `scope` explícito y fail-closed.
- Worktree/snapshot explícito para toda consulta de código.
- Límites de profundidad, filas, tiempo y bytes.
- Respuestas parciales marcadas con razones.
- Preview por defecto y detalle bajo demanda.
- Evidencia con archivo, rango, hash y tipo de relación.

---

## 7. Plan de implementación priorizado

La secuencia prioriza consistencia y evidencia antes que más inteligencia.

### P0 — Integridad del contexto de código

1. Separar el scope de conocimiento del snapshot de código por worktree.
2. Definir identidad de repositorio, worktree, HEAD y dirty state.
3. Corregir consultas para que no mezclen símbolos de snapshots diferentes.
4. Asegurar invalidación de relaciones cuando cambien archivos o hashes.

**Salida:** un Code Graph confiable cuando varios agentes trabajan en paralelo.

### P1 — Grafo semántico mínimo

1. Implementar `ReferenceResolver`.
2. Persistir relaciones `IMPORTS`, `CALLS`, `IMPLEMENTS` y `EXTENDS`.
3. Añadir sitios de evidencia y niveles de resolución.
4. Asociar tests por llamadas estáticas y convenciones diferenciadas.

**Salida:** dependencias navegables y verificables.

### P2 — Inteligencia de consulta

1. Implementar `quipu_code_guide`.
2. Implementar `quipu_code_inspect`.
3. Implementar `quipu_code_impact`.
4. Añadir ranking, resultados parciales y budgets.

**Salida:** el agente encuentra, entiende y evalúa el impacto antes de escribir.

### P3 — Arquitectura y control de cambios

1. Generar Architecture Profile.
2. Crear registro versionado de patrones.
3. Implementar `quipu_code_guard_diff`.
4. Añadir detección de obsolescencia de patrones y evidencia.

**Salida:** el agente puede comprobar si sus cambios respetan la arquitectura vigente.

### P4 — Colaboración y evaluación

1. Implementar cápsulas `MQ-EVIDENCE/1`.
2. Añadir telemetría por rol y herramienta.
3. Congelar corpus de consultas y tareas.
4. Medir recuperación, impacto, latencia, tokens y resultado de pruebas.
5. Ejecutar ablaciones antes de incorporar nuevas señales al ranking.

**Salida:** colaboración verificable y evidencia de utilidad.

### P5 — Aprendizaje por trayectorias

1. Definir eventos de desarrollo.
2. Correlacionar eventos por tarea, sesión, proyecto y worktree.
3. Construir experiencias a partir de trayectorias cerradas.
4. Evaluar estrategias de recuperación y navegación.
5. Promover aprendizajes solo con evidencia y criterios de validación.

**Salida:** el sistema mejora con el uso, sin contaminar el Knowledge Graph con inferencias no verificadas.

---

## 8. Decisiones que no conviene tomar todavía

1. **No migrar a otra base de datos.** SQLite sigue siendo suficiente para el estado actual y mantiene la distribución sencilla.
2. **No introducir embeddings como requisito de estas mejoras.** La resolución de imports, llamadas, contratos y análisis de diffs es principalmente estructural y determinista. Primero debe medirse la brecha de recuperación semántica.
3. **No construir un motor LLM que escriba directamente en los grafos.** Los modelos pueden proponer, pero la persistencia de hechos y patrones debe conservar validación, procedencia e idempotencia.
4. **No convertir inferencias en reglas arquitectónicas.** Solo los patrones confirmados deben ser normativos.
5. **No tratar co-cambios como dependencias.** Son una señal de priorización, no una relación del programa.
6. **No prometer cobertura total de lenguajes o frameworks.** Añadir adaptadores según los repositorios y tareas reales.
7. **No dejar que el Diff Guard bloquee cambios automáticamente en su primera versión.** Primero debe medirse precisión y falsos positivos.
8. **No mezclar el historial del proyecto con el contenido del worktree actual.** Una experiencia pasada puede orientar, pero su evidencia de código debe validarse contra el snapshot vigente.
9. **No registrar prompts y código completos en telemetría.** Deben medirse eventos, tiempos y resultados con datos minimizados.
10. **No añadir complejidad de ranking sin un corpus congelado.** Toda nueva señal debe probar que mejora la calidad y no degrada controles exactos.

---

## 9. Matriz de aceptación global

| ID | Capacidad | Prueba obligatoria | Condición para darla por terminada |
|---|---|---|---|
| A01 | Identidad por worktree | Dos worktrees con mismo path y distinto contenido | Cada uno recupera sus propios símbolos |
| A02 | Resolución de imports | Imports locales, aliases, externos y ambiguos | Estado correcto y evidencia verificable |
| A03 | Call graph | Fixtures de llamadas directas, métodos, overloads y dinámicas | Relaciones correctas y ambigüedad explícita |
| A04 | Guide | Consultas exactas, abiertas, ES/EN | Objetivos esperados dentro del top-K medido |
| A05 | Inspect | Símbolo único y duplicado | Definición, relaciones y límites correctos |
| A06 | Impact | Grafo con ciclos, callers y tests | Impacto acotado, sin duplicados y con parciales honestos |
| A07 | Architecture Profile | Manifiestos y layouts representativos | Perfil reproducible y fingerprint correcto |
| A08 | Patterns | Confirmación, cambio de archivo y retiro | Obsolescencia detectada y auditable |
| A09 | Diff Guard | Staged, unstaged, untracked, solapados y archivos grandes | Hallazgos trazables; cobertura parcial explícita |
| A10 | Evidence Capsule | Hash correcto, hash cambiado, HEAD distinto y ruta externa | Aceptar solo evidencia vigente y dentro del repo |
| A11 | Telemetría | Error, timeout, cache hit y agente hijo | Evento medido sin alterar el resultado de la herramienta |
| A12 | Benchmark | Corpus congelado y ablations | Mejora cuantificada sin regresión de casos exactos |
| A13 | Event Store | Trayectoria completa de una tarea | Reconstrucción reproducible y procedencia conservada |

---

## 10. Conclusión estratégica

Mnemora-Quipu no necesita convertirse en otro indexador de código. Ya tiene una base propia de persistencia, grafos, trazabilidad, parsers, scopes, recuperación y control del ciclo de vida.

Lo que necesita es una capa de inteligencia que utilice mejor esa base.

La evolución debe seguir esta dirección:

1. **De símbolos a relaciones:** resolver imports y llamadas.
2. **De relaciones a comprensión operativa:** Guide, Inspect e Impact.
3. **De conocimiento arquitectónico disperso a reglas verificables:** Architecture Profile y Patterns.
4. **De una revisión manual a verificación estructural:** Diff Guard y asociación de tests.
5. **De referencias textuales a evidencia comprobable:** cápsulas por snapshot.
6. **De scope compartido a snapshots aislados por worktree:** consistencia para agentes paralelos.
7. **De métricas de uso a evaluación de utilidad:** telemetría y benchmarks.
8. **De memoria acumulada a aprendizaje por trayectorias:** Event Store y Experience Layer.

El resultado buscado no es que Mnemora almacene más código ni que inyecte más contexto. Es que el agente pueda responder, antes de cambiar algo:

- Dónde debe intervenir.
- Qué implementación debe reutilizar.
- Qué función y contratos debe comprender.
- Qué partes pueden verse afectadas.
- Qué pruebas deben ejecutarse.
- Qué reglas arquitectónicas debe respetar.
- Qué evidencia respalda sus conclusiones.

Y después del cambio:

- Qué modificó realmente.
- Qué riesgos detectó.
- Qué verificaciones ejecutó.
- Qué resultado obtuvo.
- Qué experiencia conviene conservar para la próxima tarea.

**La prioridad inmediata es P0: aislar el Code Graph por worktree y revisión.** Antes de añadir inteligencia, debemos garantizar que cada agente está razonando sobre el código correcto. Después, el mayor retorno vendrá de implementar el grafo de llamadas y las tres consultas centrales: Guide, Inspect e Impact.
