# Mnemora-Quipu — Ingeniería inversa de OpenSPG/KAG

**Documento:** `MNEMORA_QUIPU_KAG_REVERSE_ENGINEERING.md`  
**Proyecto analizado:** [OpenSPG/KAG](https://github.com/OpenSPG/KAG)  
**Paquete y versión del código adjunto:** `openspg-kag 0.8.0`  
**Fecha del análisis:** 1 de diciembre de 2026  
**Fuente primaria:** archivo `KAG-master.zip` adjunto en esta conversación  
**SHA-256 del ZIP analizado:** `df2f5b0d3c83176ba01e44530787ad2c0cc2d0aa5d8b534febccc1db709ba8b0`  
**Licencia declarada:** Apache License 2.0; revisar también `LEGAL.md`.

---

## 0. Resumen ejecutivo

KAG (Knowledge Augmented Generation) no es solamente un extractor de tripletas ni un RAG que consulta un grafo. Es un framework compuesto por dos sistemas principales:

1. **KG-Builder:** convierte fuentes heterogéneas en varias representaciones indexadas del conocimiento. Combina documentos y fragmentos, entidades, relaciones, conceptos, eventos, tablas, resúmenes, preguntas atómicas y unidades de conocimiento.
2. **KG-Solver:** transforma preguntas complejas en planes de resolución compuestos por operaciones tipadas de recuperación, cálculo, deducción y salida. Esas operaciones pueden combinar recuperación textual, vectorial y estructural del grafo.

El valor principal de KAG para Mnemora-Quipu no es adoptar OpenSPG como infraestructura. Es extraer sus patrones de **representación multiíndice, extracción dual (schema-free / schema-constrained), vinculación entre conocimiento y evidencia original, razonamiento guiado por formas lógicas y recuperación híbrida por operadores**.

### Hallazgos más importantes

- El código adjunto declara la versión `0.8.0`.
- KAG depende del motor y de los servicios de OpenSPG para la construcción y consulta del Knowledge Graph en el flujo principal. La librería `knext` es un conjunto de clientes REST que usa `host_addr` y `project_id`.
- El código incluye un contrato abstracto `GraphStore` y una implementación Neo4j, pero el flujo principal de KAG 0.8 también utiliza `knext.GraphClient`, `SchemaClient`, `SearchClient` y APIs de OpenSPG. No es un almacenamiento SQLite autónomo.
- KAG representa el mismo corpus mediante diferentes tipos de índices: `Chunk`, `Outline`, `Summary`, `KnowledgeUnit`, `AtomicQuery` y `Table`.
- `KnowledgeUnit` amplía una tripleta: puede incorporar contenido textual, tipo de conocimiento, ontología, descripción, entidades núcleo y preguntas relacionadas.
- KAG mantiene vínculos entre índices derivados y sus fragmentos de origen. Esto permite recuperar una unidad de conocimiento y volver al pasaje probatorio original.
- El solver puede convertir una consulta en un programa lógico tipado con operaciones como `Retrieval`, `Math`, `Deduce` y `Output`.
- El recuperador híbrido agrupa retrievers por prioridad, ejecuta en paralelo los del mismo grupo, fusiona resultados y puede detener los grupos posteriores cuando ya tiene evidencia suficiente.
- El paquete implementa inferencia con LLM y embeddings, pero en el código revisado no se encontró un ciclo de entrenamiento de modelos ni un mecanismo completo de aprendizaje online de parámetros. Mnemora-Quipu debe implementar su propio Learning Engine.
- Algunas estrategias sí son transferibles a SQLite; otras dependen de capacidades que debemos reproducir en la aplicación. No debemos instalar todo KAG ni OpenSPG para incorporar sus ideas.

### Recomendación

Adoptar de KAG sus patrones de Builder, multiíndice, Knowledge Units, alineación con ontología, vínculo fuente-conocimiento, planificación lógica y retrieval por operadores. Implementarlos como módulos nativos de Mnemora-Quipu sobre SQLite, combinándolos con la temporalidad y procedencia estudiadas en Graphiti y con la memoria episódica ya proporcionada por Engram.

---

## 1. Alcance, método y límites del análisis

### 1.1 Material inspeccionado

El ZIP contiene 1.475 entradas, con los paquetes principales:

```text
KAG-master/
├── kag/
│   ├── builder/
│   ├── indexer/
│   ├── solver/
│   ├── common/
│   ├── interface/
│   ├── mcp/
│   ├── examples/
│   └── templates/
├── knext/
│   ├── schema/
│   ├── graph/
│   ├── search/
│   ├── project/
│   ├── reasoner/
│   └── thinker/
├── tests/
├── README.md
├── setup.py
├── requirements.txt
└── KAG_VERSION
```

Se revisaron especialmente:

- `README.md`, `KAG_VERSION`, `setup.py`, `requirements.txt`, `LEGAL.md`.
- `kag/builder/default_chain.py`, `runner.py`, `main_builder.py`.
- `kag/builder/component/reader/`, `splitter/`, `extractor/`, `aligner/`, `vectorizer/`, `writer/`.
- `kag/builder/model/` y `kag/interface/common/model/`.
- `kag/indexer/kag_index.py`, `kag_index_manager.py`.
- `kag/solver/main_solver.py`, `planner/`, `pipeline/`, `executor/`, `generator/`.
- `kag/common/parser/logic_node_parser.py`.
- `kag/common/graphstore/`.
- `knext/schema/`, `knext/graph/`, `knext/search/`, `knext/project/`.
- Configuraciones y ejemplos de `kag/examples/`.

### 1.2 Cómo interpretar las conclusiones

Este documento distingue tres niveles:

- **Observado en el código:** comportamiento visible en los archivos del ZIP.
- **Declarado por el proyecto:** capacidades descritas en README y notas de versión.
- **Recomendación para Mnemora-Quipu:** adaptación propuesta; no debe confundirse con una función ya implementada por KAG.

El ZIP no incluye un identificador Git verificable ni el historial completo de commits. Por tanto, la versión `0.8.0` se obtiene de `KAG_VERSION`; no se afirma que el ZIP corresponda al último commit de la rama remota.

---

## 2. Qué es KAG y qué problema intenta resolver

KAG busca resolver las limitaciones de una recuperación basada únicamente en similitud vectorial. La similitud entre texto y consulta no siempre representa la relevancia lógica requerida por una pregunta. Esto es especialmente visible cuando la tarea involucra:

- Relaciones entre múltiples entidades.
- Fechas y secuencias temporales.
- Comparaciones numéricas.
- Restricciones y atributos de dominio.
- Reglas expertas.
- Preguntas que requieren varios saltos entre hechos.

KAG combina propiedades del Knowledge Graph con recuperación de texto y razonamiento de LLM.

### 2.1 Las dos partes principales

```mermaid
flowchart TB
    SRC[Fuentes estructuradas y no estructuradas] --> B[KG-Builder]
    B --> IDX[Índices de conocimiento]
    IDX --> S[KG-Solver]
    Q[Pregunta o tarea] --> S
    S --> PLAN[Plan lógico / plan de tareas]
    PLAN --> RET[Recuperación]
    PLAN --> MATH[Cálculo]
    PLAN --> DED[Inferencia / deducción]
    RET --> CTX[Contexto y evidencias]
    MATH --> CTX
    DED --> CTX
    CTX --> GEN[Generación y respuesta]
    GEN --> OUT[Resultado con referencias]
```

**KG-Builder** transforma fuentes en datos estructurados, subgrafos e índices.  
**KG-Solver** organiza operaciones para responder una pregunta con soporte de esos índices.

El README del snapshot declara una tercera parte conceptual, `kag-model`, pero indica que el código abierto de esa entrega se concentra en Builder y Solver, y que la parte de modelo se publicaría progresivamente. El ZIP incluye prompts y adaptadores relacionados con KAG-Thinker, pero no un pipeline integral de entrenamiento de pesos del modelo.

### 2.2 Diferencia práctica frente a un RAG básico

| RAG básico | KAG |
|---|---|
| Busca fragmentos por similitud | Combina varias representaciones e índices |
| La unidad principal suele ser el chunk | Trabaja con chunks, entidades, relaciones, KUs, tablas, outlines y resúmenes |
| El LLM recibe contexto y genera | El planner determina qué operaciones ejecutar |
| La lógica suele quedar implícita en el prompt | Puede expresarse en una forma lógica estructurada |
| El resultado puede perder trazabilidad | La estructura permite volver del conocimiento al chunk de origen |
| Una estrategia de retrieval dominante | Recuperadores especializados y combinables |

La ventaja no es que cada componente sea novedoso por separado. Es la coordinación explícita entre representación, recuperación y resolución lógica.

---

## 3. Dependencia estructural de OpenSPG

Este punto es crítico para la decisión tecnológica de Mnemora-Quipu.

### 3.1 Qué contiene el repositorio KAG

El código es principalmente un framework cliente y de orquestación:

- Componentes para leer, dividir, extraer, alinear, vectorizar y escribir.
- Interfaces y registries para instanciar componentes desde YAML.
- Index managers que conectan extractores y retrievers.
- Pipelines de planificación y ejecución.
- Clientes `knext` para acceder al proyecto, schema, graph, search y reasoner de OpenSPG.

En `kag/common/conf.py`, la configuración de proyecto utiliza campos como:

```yaml
project:
  host_addr: http://127.0.0.1:8887
  id: "1"
  namespace: Example
  language: en
```

En `knext/graph/client.py`, `knext/schema/client.py` y `knext/search/client.py` se observa la dependencia de APIs remotas. `KGWriter` utiliza `GraphClient.write_graph()`.

### 3.2 Qué significa esto

Instalar KAG con `pip install -e .` no equivale a desplegar todo el servicio de conocimiento. El modo de producto del README utiliza Docker Compose para iniciar OpenSPG y sus dependencias. El toolkit de desarrollador también presupone que el engine y los servicios dependientes estén disponibles.

El paquete incluye además una interfaz `GraphStore`, una implementación `Neo4jClient` y un `MemoryGraph`. Estas piezas no deben confundirse con el flujo predeterminado del Builder 0.8, que emplea clientes REST de OpenSPG.

### 3.3 Dependencias visibles

El `requirements.txt` del snapshot declara, entre otras:

- `neo4j`
- `networkx`
- `openai`
- `ollama`
- `mcp`
- `pandas`
- `numpy`
- `pydantic`
- `zodb`
- `pyodps`
- `diskcache`
- `portalocker`
- `requests`

Esto confirma que KAG es un toolkit de tamaño considerable y con integraciones múltiples; no es una pequeña librería autónoma de SQLite.

### 3.4 Decisión para Mnemora-Quipu

No desplegar OpenSPG para la primera versión. Reproducir sus patrones valiosos con contratos internos:

- `KnowledgeSchemaRepository`
- `KnowledgeGraphRepository`
- `EvidenceRepository`
- `IndexRepository`
- `RetrievalProvider`
- `ReasoningOperator`
- `IngestionPipeline`

Cada interfaz tendrá una implementación SQLite. Si en el futuro se necesita un grafo remoto, el contrato permitirá agregar un adaptador sin rehacer el dominio.

---

## 4. KG-Builder: reconstrucción del pipeline de ingesta

El Builder está compuesto por piezas intercambiables. La cadena no está acoplada a un único formato.

### 4.1 Cadena de construcción

`kag/builder/default_chain.py` define cadenas para datos estructurados y no estructurados.

Para fuentes no estructuradas, el patrón es:

```text
Reader
  → Splitter
  → Extractor(s)
  → Vectorizer
  → PostProcessor
  → Writer
```

Para datos estructurados:

```text
Mapping
  → [Vectorizer]
  → Writer
```

El operador `>>` conecta componentes de la cadena. Las interfaces declaran `input_types`, `output_types` y componentes registrables.

Esto es una buena decisión de arquitectura: los pasos se pueden reemplazar sin modificar todo el pipeline.

### 4.2 Escaneo y lectura de fuentes

Los scanners generan unidades de entrada: archivos, directorios, datasets, JSON, CSV y otras fuentes.

Los readers observados incluyen:

- TXT.
- PDF.
- DOCX.
- Markdown.
- Diccionarios y datos ya estructurados.
- Conversión de estructura Markdown a subgrafos.

El lector Markdown mantiene una jerarquía de títulos (`MarkdownNode`), vincula los fragmentos con títulos y detecta tablas. No trata el documento como una cadena plana.

**Lección:** la estructura de origen es conocimiento. Una sección, una tabla y un fragmento no son elementos equivalentes.

### 4.3 Segmentación

KAG contiene segmentadores por longitud, patrón, outline, tablas y semántica.

El `SemanticSplitter` utiliza un LLM para decidir puntos de corte y generar nombres/abstractos de segmentos. Después crea nuevos `Chunk` y vuelve a segmentar recursivamente aquellos que superan el límite.

No debe utilizarse obligatoriamente para todos los documentos: consume LLM y su resultado debe validarse. Para Mnemora conviene el orden:

1. Conservar estructura nativa del formato.
2. Aplicar segmentación determinista cuando sea suficiente.
3. Utilizar segmentación semántica cuando un bloque no pueda dividirse bien por longitud o estructura.
4. Conservar offsets, páginas, títulos y relación padre-hijo.

### 4.4 Modelo Chunk

`kag/interface/common/model/chunk.py` define `Chunk` con:

- `id`
- `name`
- `content`
- `type` (`TEXT` o `TABLE`)
- `kwargs` adicionales

Su `hash_key` se deriva del identificador, nombre y contenido. Este hash puede utilizarse para checkpoint y deduplicación de procesamiento.

**Adaptación:** cada chunk de Mnemora debe poder rastrearse hasta source, versión, página/ubicación, ruta/commit si es código, y sección padre.

---

## 5. Los extractores y la construcción del conocimiento

KAG no utiliza un único extractor para todo. La versión incluye modos diferentes de extracción.

### 5.1 Schema-free extraction

Archivo: `kag/builder/component/extractor/schema_free_extractor.py`.

El flujo general es:

1. Reconocimiento de entidades (NER).
2. Normalización/estandarización de nombres.
3. Extracción de tripletas.
4. Ensamblaje de subgrafo.
5. Asociación del subgrafo con el chunk fuente.
6. Tratamiento específico de tablas cuando corresponda.

El modo schema-free permite descubrir tipos y relaciones que no fueron predefinidos de forma rígida. No significa ausencia absoluta de schema: el código carga el schema del proyecto y utiliza tipos básicos y fallback como `Others` para normalizar los resultados.

**Cuándo sirve:** exploración inicial de una base de conocimiento, documentación técnica desconocida, repositorios nuevos o investigación donde no se conoce de antemano la ontología completa.

### 5.2 Schema-constrained extraction

Archivo: `kag/builder/component/extractor/schema_constraint_extractor.py`.

Carga el schema desde `SchemaClient`, y utiliza:

- NER.
- Estandarización de entidades.
- Extracción de relaciones.
- Extracción de eventos.
- Tipos, propiedades y relaciones permitidos por el schema del proyecto.

El schema actúa como restricción para reducir la variabilidad de la extracción. Es adecuado cuando las entidades y relaciones relevantes están conocidas y deben respetar una ontología de dominio.

**Lección para Mnemora:** debemos permitir dos modos. Descubrimiento abierto para conocimiento nuevo y extracción tipada para dominios o módulos con contratos definidos.

### 5.3 KnowledgeUnitExtractor: la aportación más valiosa del Builder

Archivo: `kag/builder/component/extractor/knowledge_unit_extractor.py`.

El `KnowledgeUnitSchemaFreeExtractor` combina:

- Extracción de entidades.
- Enriquecimiento/estandarización de Knowledge Units.
- Extracción de tripletas.
- Ensamblaje de subgrafos.
- Relación entre unidades de conocimiento, entidades y chunks.

El pipeline principal (`_invoke`) hace:

```text
passage = título + contenido del chunk
entities = NER(passage)
subgraph = construir nodos de entidades
knowledge_units = LLM.extraer_KU(passage, entities)
triples = LLM.extraer_tripletas(passage, entities)
construir nodos KnowledgeUnit
conectar entidades y KUs
conectar entidades y chunk fuente
```

En la ruta asíncrona, la extracción de tripletas y KUs se ejecuta con `asyncio.gather()` después del NER.

#### Cómo modela una KnowledgeUnit

El código crea Knowledge Units a partir de tripletas y de resultados adicionales del LLM.

Para una tripleta, el código produce un objeto de la forma:

```json
{
  "content": "sujeto predicado objeto",
  "knowledgetype": "triple",
  "core_entities": "sujeto,predicado,objeto"
}
```

Para las KUs que no son tripletas, genera identificadores hash a partir del nombre y parte del contenido.

También procesa `ontology` como una ruta jerárquica separada por `->`, creando nodos `SemanticConcept` y relaciones `isA`. La unidad se vincula con su concepto semántico mediante `semantictype`.

Las propiedades del schema pueden convertirse en nodos y relaciones cuando el tipo de destino no es un tipo básico.

Finalmente, las KUs se conectan a sus entidades núcleo y a los chunks de origen.

#### Por qué es valioso

Una tripleta aislada expresa una relación, pero puede ser demasiado escueta para recuperar el razonamiento original. Una KnowledgeUnit añade descripción, contexto conceptual, contenido y entidades núcleo.

Para Mnemora, una KU debe convertirse en una unidad verificable de conocimiento, no en una frase libre sin estructura.

Propuesta de estructura propia:

```json
{
  "id": "ku_...",
  "kind": "fact | rule | procedure | decision | observation | explanation",
  "statement": "El módulo X depende de Y",
  "subject_id": "module_x",
  "predicate": "DEPENDS_ON",
  "object_id": "module_y",
  "description": "Explicación contextual...",
  "concept_path": ["Software", "Architecture", "Dependency"],
  "source_chunk_ids": ["chunk_..."],
  "confidence": 0.91,
  "validation_status": "candidate",
  "valid_time": {},
  "recorded_time": {}
}
```

Esta estructura es una adaptación recomendada; no es el schema exacto de KAG.

### 5.4 Extractores de índices auxiliares

El snapshot implementa varios extractores especializados:

| Índice | Qué representa | Cómo se construye | Uso de recuperación |
|---|---|---|---|
| `Chunk` | Fragmentos originales | Split y persistencia del texto | Recuperar pasajes |
| `Outline` | Jerarquía de documento | Títulos y relaciones padre-hijo | Buscar sección y expandir a chunks |
| `Summary` | Resumen de fragmento | LLM resume cada chunk | Recuperación de alto nivel y expansión al chunk |
| `AtomicQuery` | Preguntas respondibles sobre un chunk | LLM genera preguntas atómicas | Consultar preguntas similares y regresar a chunks |
| `Table` | Datos tabulares y su contexto | Extractor especializado de tablas | Recuperar tabla y fragmentos asociados |
| `KnowledgeUnit` | Hechos y unidades estructuradas | NER + KUs + tripletas + ontología | Grafo, conceptos y recuperación de evidencia |

No todas las fuentes necesitan todos los índices. El costo debe decidir qué índices se generan.

### 5.5 Índices cruzados: conocimiento ↔ fragmento original

Esta es una de las ideas centrales de KAG.

El conocimiento estructurado no sustituye al texto que lo originó. KAG mantiene relaciones entre:

- Entidad y chunk.
- KnowledgeUnit y entidad.
- KnowledgeUnit y chunk.
- Summary y chunk.
- Outline y chunk.
- AtomicQuery y chunk.
- Table y chunk.

Esto permite una recuperación en dos direcciones:

- Desde el fragmento hacia el conocimiento estructurado derivado.
- Desde el conocimiento estructurado hacia el fragmento que lo respalda.

**Para Mnemora, todo hecho o procedimiento relevante debe poder abrir su evidencia.** La wiki y el grafo serán representaciones derivadas y navegables, mientras que las fuentes originales seguirán siendo el respaldo probatorio.

### 5.6 Alineación y unión de subgrafos

`KAGAligner` recibe subgrafos y combina nodos y aristas, evitando duplicados mediante igualdad de objetos.

Esto es una operación sencilla de unión, no una solución integral de entity resolution. La resolución semántica, normalización e identidad deben ocurrir antes o durante la consolidación.

Para Mnemora se recomienda separar:
- `SubgraphAssembler`: unir resultados de extractores.
- `EntityResolver`: determinar identidad.
- `FactResolver`: deduplicar y resolver conflictos.
- `EvidenceBinder`: adjuntar referencias a fuentes.
- `GraphCommitter`: persistir de forma transaccional.

---

## 6. IndexManager: cómo KAG decide qué construir y cómo recuperar

Archivos:
- `kag/indexer/kag_index.py`
- `kag/indexer/kag_index_manager.py`

KAG v0.8 introduce una gestión configurable de índices. Cada tipo de índice define un extractor y uno o varios retrievers asociados. La construcción y la consulta quedan coordinadas por el `IndexManager`.

### 6.1 Index types observados

El código registra:

- `atomic_query_index`
- `chunk_index`
- `table_index`
- `summary_index`
- `outline_index`
- `kag_hybrid_index`

### 6.2 Ejemplos de estrategia por índice

**Chunk Index**

- No hace extracción compleja.
- Divide y guarda texto.
- Construye búsqueda textual/vectorial.
- Es el camino barato y rápido.

**Summary Index**

- Genera resumen de cada chunk.
- Conecta summary con sus chunks.
- La recuperación del resumen permite volver a contenido más detallado.

**Outline Index**

- Conserva jerarquía documental.
- Usa relaciones `childOf`.
- Recupera el nodo de outline y sus chunks relacionados.

**Atomic Query Index**

- Genera preguntas independientes que pueden ser respondidas por el chunk.
- Indexa esas preguntas.
- Recupera preguntas parecidas y luego el chunk correspondiente.

**Table Index**

- Extrae tablas y contexto antes/después.
- Puede representar filas/columnas y resúmenes.
- Enlaza la tabla con su chunk fuente.

**KAG Hybrid Index**

Combina Knowledge Units, estructura del grafo y chunks. El manager construye una estrategia de extracción basada en `knowledge_unit_extractor` y una estrategia de recuperación con tres rutas principales: grafo restringido, grafo libre y recuperación vectorial de chunks.

### 6.3 Lección para Mnemora

No diseñar una única estrategia de ingesta. Definir perfiles de índice y decidir qué representaciones se necesitan según el tipo de fuente y el caso de uso.

Ejemplos:

| Fuente | Índices recomendados |
|---|---|
| Conversación de agente | Episodio, KnowledgeUnits, relaciones, resumen |
| Markdown de arquitectura | Chunk, Outline, Summary, KnowledgeUnits |
| Repositorio de código | Archivo, símbolo, dependencia, fragmento, relaciones de código |
| PDF de investigación | Chunk, Outline, Summary, KnowledgeUnits, citas |
| CSV/tabla | Table/Record, columnas, valores normalizados, chunk/contexto |
| Log de ejecución | Episode, Event, Error, Action, Outcome, relaciones temporales |
| Skill | Procedure/Skill, pasos, precondiciones, resultado y evidencias |

---

## 7. KG-Solver: ingeniería inversa del razonamiento

El solver no se limita a ejecutar una búsqueda y pedir una respuesta final al LLM. Tiene planners, executors, context, pipelines y generators.

### 7.1 Arquitectura general

```mermaid
flowchart TB
    Q[Consulta / tarea] --> P[Planner]
    TOOLS[Catálogo de executors] --> P
    P --> PLAN[Plan / DAG o siguiente operación]
    PLAN --> EX[Executor seleccionado]
    EX --> R[Retriever]
    EX --> M[Math]
    EX --> D[Deduce]
    EX --> O[Output]
    R --> C[Context / variables / evidencias]
    M --> C
    D --> C
    O --> C
    C --> P
    C --> G[Generator]
    G --> A[Respuesta con referencias]
```

### 7.2 Static Planner y plan DAG

`KAGStaticPlanner` recibe:
- La consulta.
- El schema de los executors disponibles.
- El prompt de planificación.

El prompt general exige que la consulta se divida en problemas atómicos y que las dependencias se representen como DAG.

`Task.create_tasks_from_dag()` transforma el JSON del plan en tareas relacionadas. Las tareas sin dependencia pueden ejecutarse en paralelo. El pipeline agrupa tareas por nivel y ejecuta cada grupo con `asyncio.gather()`.

Esto permite separar una consulta compleja en operaciones independientes.

Ejemplo conceptual:

```text
Pregunta:
  ¿Qué módulo depende de una biblioteca que cambió en el último commit?

Tarea 1: identificar el último commit
Tarea 2: obtener los archivos modificados
Tarea 3: identificar dependencias de esos archivos
Tarea 4: localizar módulos que usan esas dependencias
Tarea 5: sintetizar y citar los hallazgos
```

Las tareas 1, 2 o 3 pueden tener dependencias explícitas; el DAG determina cuándo una operación se puede ejecutar.

### 7.3 Iterative Planner

`KAGIterativePlanner` recibe también el historial de tareas previas y sus resultados. El `KAGIterativePipeline` genera una operación, la ejecuta, añade el resultado al contexto y vuelve a planificar hasta que el modelo selecciona el executor de finalización o se alcanza el máximo de iteraciones.

Diferencia:
- **Static:** define un plan inicial de varias tareas y ejecuta por grupos dependientes.
- **Iterative:** decide progresivamente el siguiente paso a partir de los resultados ya obtenidos.

Para Gentle-Shell es útil conservar ambos patrones:
- Plan DAG para tareas conocidas y paralelizables.
- Loop iterativo para investigación y diagnóstico donde el hallazgo determina el siguiente paso.

### 7.4 Logical Form: representar el razonamiento como operaciones

La planificación lógica usa operadores como:

- `Retrieval(s, p, o)`
- `Math(content, target)`
- `Deduce(op, content, target)`
- `Output(alias)`

El prompt `default_lf_static_planning` muestra ejemplos donde el LLM descompone una pregunta y genera una secuencia de operaciones con variables y alias.

Ejemplo conceptual:

```text
Retrieval(
  s=project,
  p=has_module,
  o=module
)

Retrieval(
  s=module,
  p=depends_on,
  o=library
)

Math(
  content=[versions],
  target="select changed dependency"
)

Output(result)
```

El código `logic_node_parser.py` convierte expresiones en clases tipadas:
- `GetSPONode`
- `MathNode`
- `DeduceNode`
- `GetNode`
- `SearchNode`

`ParseLogicForm` usa el schema del proyecto para estandarizar entidades y relaciones. La parser conserva alias para referirse a resultados de pasos anteriores.

**Aportación para Mnemora:** el plan de razonamiento debe ser una estructura de datos verificable, no una cadena de pensamiento libre que luego no se pueda validar ni ejecutar.

Recomendación: usar JSON/Pydantic o un AST tipado, con operaciones permitidas, argumentos explícitos, dependencias, límites de costo y referencias a evidencia. No copiar sin cambios el parser regex de KAG.

### 7.5 Operadores de razonamiento

**Retrieval**

Busca evidencia en grafo y texto. Puede realizar consultas SPO y recorridos de varios pasos.

**Math**

Hace operaciones numéricas, ordenamientos, conteos y comparaciones. El `PyBasedMathExecutor` genera código Python con LLM y lo ejecuta en un subprocess con timeout configurado (por defecto 5 segundos).

**Deduce**

Usa prompts diferenciados para:
- Choice.
- Multi-choice.
- Entailment.
- Judgement.
- Extract.

El deducer opera sobre los resultados recuperados o valores del contexto. El prompt exige que la información provenga de los documentos recuperados y no de conjeturas propias.

**Output**

Selecciona un alias o resultado para devolver la respuesta final.

### 7.6 Precaución de seguridad: Math Executor

No copiar el `PyBasedMathExecutor` de manera directa para Mnemora. Aunque utiliza un subprocess y timeout, el código fuente visible no constituye por sí solo un sandbox de seguridad robusto para ejecutar código arbitrario generado por un LLM.

Para Mnemora:
- Preferir operaciones aritméticas/fechas/listas mediante funciones tipadas.
- Si se ejecuta código, hacerlo en un sandbox real, con filesystem, red, recursos y permisos restringidos.
- Validar la salida y registrar el código y su procedencia.
- No permitir que el resultado altere el sistema sin autorización.

---

## 8. Recuperación híbrida: tres caminos complementarios

En el `KAGHybridIndexManager`, la recuperación se construye con tres familias.

### 8.1 KG-CS: Knowledge Graph Constrained Search

Archivo de referencia: `kg_cs/default_kg_cs_retriever.py`.

- Usa entity linking con umbral alto.
- Utiliza selección de rutas exactas de un salto.
- Emplea el logical form para recuperar relaciones concretas.
- Es apropiado cuando la pregunta tiene estructura clara o se conoce la entidad.

Ejemplo:
```text
¿De qué biblioteca depende el módulo Auth?
```

Se transforma en una búsqueda estructural del tipo:
```text
Module(Auth) ── DEPENDS_ON ──> Library
```

### 8.2 KG-FR: Knowledge Graph Free Retrieval

Archivo de referencia: `kg_fr/default_kg_fr_retriever.py`.

- Usa entity linking más flexible.
- Selecciona caminos fuzzy.
- Puede recuperar relaciones aproximadas.
- Usa PPR para recuperar chunks relacionados con las entidades.
- Es útil cuando la pregunta es ambigua o no tiene un logical form completamente definido.

### 8.3 RC: Retrieval de chunks

Archivo: `rc/default_rc_retriever.py`.

- Embedding de la consulta.
- Recuperación vectorial de chunks.
- Recupera candidatos para la pregunta y la subpregunta.
- Fusiona los resultados, conservando el score más alto por documento.

### 8.4 KAG Hybrid Retrieval Executor

Archivo: `kag_hybrid_retrieval_executor.py`.

El ejecutor:
1. Agrupa retrievers por `priority`.
2. Ordena los grupos por prioridad ascendente.
3. Ejecuta en paralelo todos los retrievers del mismo grupo usando `ThreadPoolExecutor`.
4. Registra tiempos y resultados.
5. Fusiona las salidas cuando hay más de un retriever.
6. Comprueba si ya hay SPO, chunks o documentos suficientes.
7. Detiene los grupos posteriores si existe material recuperado.
8. Puede seleccionar contexto con un LLM.
9. Genera resumen con la evidencia elegida.

Esto es más sofisticado que ejecutar indiscriminadamente todos los índices: KAG permite una recuperación escalonada en función de prioridad y suficiencia.

**Adaptación Mnemora:** Retrieval Router con perfiles de coste:
- Primero identidad y consultas estructurales baratas.
- Después FTS5 y metadatos.
- Luego embeddings y navegación del grafo.
- Por último reranking o razonamiento LLM más costoso.
- La política aprende cuándo un resultado es suficiente, sin detenerse solo porque existe algún resultado irrelevante.

---

## 9. Conexión entre estructura documental y razonamiento

KAG conserva Outline, Summary, Table y Chunk como índices distintos, pero conectados.

Esto permite una navegación jerárquica:

```text
Documento
  └── Sección / Outline
        ├── Summary
        ├── Chunk 1
        ├── Chunk 2
        └── Table
```

Una consulta puede localizar primero una sección o resumen, y después expandirse hacia los fragmentos originales. Se evita recuperar grandes cantidades de texto cuando basta una vista general y se evita responder solo con resúmenes cuando se requiere evidencia exacta.

En Mnemora, la LLM-Wiki puede cumplir un rol complementario:
- Wiki = conocimiento compilado y navegable para humanos/agentes.
- Graph = identidades, relaciones, hechos y temporalidad.
- Indices = distintas formas de recuperar la evidencia.
- Source chunks = contenido original e inmutable.
- Engram = experiencias episódicas y memoria de ejecución.

---

## 10. KAG y Machine Learning: qué hace y qué no hace

KAG emplea:
- LLM para extracción, normalización, planificación y deducción.
- Embeddings para indexar y recuperar texto/conocimiento.
- Modelos de reranking y selección de contexto.
- Prompts específicos para diferentes operaciones.
- Control de concurrencia, caché y checkpoints.

En el snapshot revisado no se observa un pipeline completo de:
- Entrenamiento supervisado de modelos propios.
- Actualización online de pesos.
- Aprendizaje por recompensa del planner.
- Entrenamiento continuo del retriever.
- Evaluación y promoción automática de skills según resultados del harness.

Por tanto, no se debe clasificar KAG como un sistema que aprende automáticamente de sus ejecuciones. Es un framework de construcción y razonamiento con LLM, embeddings y operadores.

### Qué tomar para el Learning Engine de Mnemora

El diseño de KAG ofrece una superficie observable para aprender:
- Qué index types se consultaron.
- Qué retriever encontró la evidencia.
- Qué puntuaciones y resultados se obtuvieron.
- Cuánto tardó cada ruta.
- Qué operador resolvió cada subproblema.
- Qué evidencias terminaron respaldando una respuesta.
- Qué plan llegó a un resultado correcto.

El ML transversal de Mnemora puede utilizar esos registros para optimizar:
1. Selección de índices.
2. Orden y prioridad de retrievers.
3. `top_k` y umbrales.
4. Cuándo expandir al grafo.
5. Cuándo utilizar el LLM para desambiguar.
6. Qué operador o skill es más adecuado para una clase de tarea.
7. Cuándo detener recuperación por suficiencia de evidencia.

Primero se recopilan trazas y evaluaciones fiables; después se entrena o adapta un ranking/política. No se actualiza el comportamiento compartido a partir de una sola ejecución no validada.

---

## 11. Qué aporta KAG a Mnemora-Quipu

### 11.1 Aportes prioritarios

| Aporte de KAG | Valor para Mnemora | Prioridad |
|---|---|---|
| Knowledge Units | Unidad reutilizable entre hechos, reglas y procedimientos | P0 |
| Schema / Ontology | Consistencia de tipos y relaciones | P0 |
| Cross-indexing conocimiento-fuente | Trazabilidad hasta la evidencia | P0 |
| Builder modular | Ingesta desacoplada por conectores y extractores | P0 |
| IndexManager | Selección de índices por escenario | P0 |
| Logical Forms | Razonamiento ejecutable y auditable | P1 |
| Hybrid Retrieval | Recuperación combinada de hechos y texto | P1 |
| Prioritized retrievers | Optimización de latencia/costo | P1 |
| Atomic Queries | Preguntas específicas para recuperar chunks | P2 |
| Summaries / Outline | Navegación macro-micro del conocimiento | P1 |
| Table extraction | Lectura de datos estructurados | P2 |
| PPR y communities | Expansión estructural avanzada | P2 |

### 11.2 Qué no debemos copiar literalmente

1. **OpenSPG como dependencia obligatoria.** Nuestro objetivo es SQLite local y un sistema autónomo.
2. **`knext` y sus clientes REST.** Deben sustituirse por repositorios internos.
3. **La implementación del `KGWriter`.** La persistencia debe ser propia y transaccional.
4. **El parser basado en expresiones regulares para la forma lógica.** Necesitamos AST o JSON estricto.
5. **Ejecución de Python generado por LLM sin sandbox.** Riesgo de ejecución arbitraria.
6. **Todos los índices para todas las fuentes.** Puede disparar tokens, almacenamiento y latencia.
7. **La igualdad superficial de nodos como deduplicación definitiva.** La identidad necesita reglas deterministas, aliases, contexto y validación.
8. **La persistencia de comunidades como verdad primaria.** Las comunidades y resúmenes globales deben ser proyecciones derivadas.
9. **El modo de despliegue completo de producto.** No es necesario para aprovechar las ideas en nuestra arquitectura.

---

## 12. Diseño propuesto para Mnemora-Quipu sobre SQLite

Esta sección es una propuesta propia inspirada en KAG y Graphiti; no es una descripción de las tablas originales de KAG.

### 12.1 Componentes

```mermaid
flowchart TB
    HS[Gentle-Shell / Engram / Files / Git / Web] --> IC[Source Connectors]
    IC --> IP[Ingestion Pipeline]
    IP --> PARSE[Readers & Parsers]
    PARSE --> SPLIT[Structure-aware Splitter]
    SPLIT --> EX[Entity / Fact / KU Extractors]
    EX --> ALIGN[Ontology & Entity Alignment]
    ALIGN --> VALID[Validation / Dedup / Conflict Resolution]
    VALID --> IDX[Index Materializer]
    IDX --> DB[(mnemora.db)]
    DB --> RET[Hybrid Retrieval Router]
    RET --> LF[Logical Plan / Typed Operators]
    LF --> ACT[Retrieval / Graph / Math / Deduce / Tools]
    ACT --> RES[Evidence-grounded Result]
    RES --> FB[Feedback & Evaluation]
    FB --> ML[Learning Engine]
    ML --> RET
    ML --> IP
    ML --> LF
```

### 12.2 Tablas lógicas recomendadas

La implementación puede cambiar detalles, pero estos conceptos deberían estar presentes.

**Fuentes y fragmentos**
- `mq_sources`: fuente original, URI/ruta, tipo, hash, versión, fecha.
- `mq_documents`: documento lógico y metadatos.
- `mq_chunks`: fragmentos, contenido, offsets, página, título/parent y hash.
- `mq_chunk_links`: relaciones entre chunks, secciones, tablas y fuentes.

**Schema y ontología**
- `mq_schema_types`: tipos de entidad, evento, concepto e índice.
- `mq_schema_properties`: atributos tipados y reglas.
- `mq_schema_relations`: relaciones permitidas, dominio/rango y cardinalidad.
- `mq_schema_versions`: versiones del schema y migraciones.

**Grafo y conocimiento**
- `mq_nodes`: entidades, conceptos, proyectos, módulos, agentes, skills y eventos.
- `mq_edges`: relaciones tipadas entre nodos.
- `mq_facts`: afirmaciones con sujeto, predicado, objeto/valor, alcance y temporalidad.
- `mq_knowledge_units`: unidades de conocimiento enriquecidas.
- `mq_evidence`: fuente, chunk, ubicación y método que respalda una afirmación.
- `mq_fact_evidence`: vínculo muchos-a-muchos entre hechos y evidencias.
- `mq_entity_aliases`: nombres alternativos y normalizaciones.

**Índices y derivados**
- `mq_summaries`: resúmenes y jerarquía.
- `mq_outlines`: estructura de documentos.
- `mq_atomic_queries`: preguntas atómicas vinculadas a chunks.
- `mq_tables`: tablas extraídas y su contexto.
- `mq_embeddings`: vector, modelo, dimensión y versión del contenido.
- FTS5 para texto de chunks, KUs, resúmenes y preguntas.

**Razonamiento y aprendizaje**
- `mq_reasoning_runs`: consulta, plan y versión de planner.
- `mq_reasoning_steps`: operación, argumentos, dependencias y salida.
- `mq_retrieval_traces`: índices/rutas utilizadas, ranking y costos.
- `mq_feedback`: evaluación humana o automatizada.
- `mq_strategy_stats`: rendimiento de estrategias por tarea.
- `mq_skills`: skills y procedimientos versionados.
- `mq_skill_evaluations`: pruebas, ejecuciones y tasa de éxito.

### 12.3 Estrategias realizables en SQLite

| Capacidad | Implementación |
|---|---|
| Nodos y aristas | Tablas relacionales |
| Traversal de varios saltos | `WITH RECURSIVE` |
| Índice de texto | SQLite FTS5 |
| Índices B-tree | Índices SQLite normales |
| Temporalidad | Campos `valid_from`, `valid_to`, `recorded_at`, `superseded_at` |
| Evidencias | Tablas de fuente y relaciones |
| Subgrafos | Materialización de conjuntos de nodos/aristas |
| RRF / MMR | Código de aplicación |
| Cosine similarity | Cálculo en aplicación para conjuntos pequeños/medianos |
| Embeddings | BLOB o representación serializada con metadatos |
| Community detection | Algoritmo en aplicación sobre subgrafo |
| PageRank/PPR | Cálculo en aplicación en lotes o subgrafos |

SQLite no aporta por sí solo un motor vectorial nativo de alto rendimiento. Para empezar, almacenar embeddings y calcular similitud exacta sobre candidatos filtrados es viable. Si el volumen lo justifica, evaluar una extensión como `sqlite-vec` o una implementación ANN como componente opcional. No introducir una base adicional hasta que las métricas lo exijan.

### 12.4 KnowledgeUnit propuesta

Conviene que Mnemora extienda el patrón KAG, no que lo copie literalmente.

Tipos de KU iniciales:
- `fact`: hecho sobre una entidad o sistema.
- `rule`: regla o restricción.
- `procedure`: pasos para realizar una tarea.
- `decision`: decisión y justificación.
- `observation`: dato observado durante una ejecución.
- `hypothesis`: afirmación no confirmada.
- `error_pattern`: patrón de fallo.
- `solution`: método de resolución.
- `strategy`: estrategia evaluable.
- `concept`: conocimiento definicional.

Cada KU debe poder enlazarse a:
- Uno o más nodos del grafo.
- Uno o más chunks fuente.
- Uno o más episodios Engram.
- Una versión de schema.
- Un estado de validación.
- Una validez temporal.

### 12.5 Estado de validación

No permitir que la extracción LLM convierta automáticamente una hipótesis en conocimiento consolidado.

Estados recomendados:
- `candidate`: extraído, no validado.
- `supported`: respaldado por una o más fuentes.
- `validated`: comprobado por test, evidencia independiente o revisión.
- `disputed`: existe contradicción no resuelta.
- `superseded`: reemplazado por conocimiento posterior.
- `rejected`: se demostró incorrecto.

El motor de retrieval debe poder ponderar el estado de validación.

---

## 13. Integración con Engram y la arquitectura estudiada de Graphiti

KAG y Graphiti aportan piezas distintas:

| Sistema | Aporte principal |
|---|---|
| Engram | Memoria episódica, sesiones y recuerdos del harness |
| Graphiti | Grafo temporal, hechos bitemporales y procedencia |
| KAG | Schema, representación multiíndice, Knowledge Units y razonamiento guiado por operadores |
| LLM-Wiki | Conocimiento compilado, páginas y navegación legible |
| Mnemora-Quipu | Integración, políticas de memoria y aprendizaje adaptativo |

La integración recomendada:

1. Engram conserva el registro episódico original.
2. Mnemora ingiere referencias a episodios, no duplica innecesariamente el texto.
3. KAG-inspired Builder extrae entidades, hechos, KUs, resúmenes y relaciones.
4. La capa Graphiti-inspired mantiene temporalidad y evidencias.
5. La LLM-Wiki compila conocimiento y referencias cruzadas.
6. El Solver ejecuta planes con operadores tipados.
7. El Learning Engine evalúa qué recuperaciones, índices y planes funcionaron mejor.

No compartir tablas internas con Engram. Mantener su contrato e importar/consultar sus episodios mediante su API, MCP o una integración explícita.

---

## 14. Ejemplo aplicado a Gentle-Shell

### Escenario: investigar un fallo introducido por un cambio de código

Pregunta:
> ¿Por qué fallan las pruebas del módulo de autenticación después del último commit y qué solución funcionó anteriormente?

### Ingesta previa

Mnemora mantiene:

- `Repository`: repositorio.
- `Commit`: cambio.
- `File`: archivo.
- `Symbol`: función/clase.
- `Module`: módulo Authentication.
- `Test`: prueba.
- `ErrorPattern`: fallo conocido.
- `Solution`: solución documentada.
- `Episode`: ejecución anterior.
- `KnowledgeUnit`: hecho o procedimiento.

Vínculos:
```text
Commit ── MODIFIES ──> File
File ── DEFINES ──> Symbol
Symbol ── BELONGS_TO ──> Module
Test ── TESTS ──> Module
Episode ── OBSERVED ──> ErrorPattern
Solution ── RESOLVES ──> ErrorPattern
Solution ── VALIDATED_BY ──> Test
```

### Plan lógico de investigación

```text
1. Recuperar último commit.
2. Identificar archivos y símbolos modificados.
3. Encontrar pruebas afectadas.
4. Buscar episodios y errores históricos equivalentes.
5. Recuperar soluciones previas y sus evaluaciones.
6. Comparar las diferencias de código.
7. Formular hipótesis y ejecutar pruebas permitidas.
8. Registrar resultado, evidencia y aprendizaje.
```

El Solver no tiene que llamar a todos los retrievers en todos los pasos. Puede utilizar:
- Git/AST retrieval para cambios y símbolos.
- FTS5 para mensajes y errores.
- Graph traversal para dependencias.
- Semantic retrieval para soluciones parecidas.
- Math o herramientas de análisis para comparaciones.
- Deduce para generar hipótesis que luego se verifican con pruebas.

Al finalizar, Mnemora crea un episodio de resultado y actualiza el conocimiento solamente después de evaluar la ejecución.

---

## 15. Roadmap de adopción

### P0 — Knowledge Builder y contratos

- Definir schema y ontología de Mnemora.
- Crear Source, Document, Chunk, Entity, Fact, KU y Evidence.
- Incorporar readers y splitters.
- Implementar extracción schema-free y schema-constrained.
- Implementar deduplicación y procedencia.
- Persistencia SQLite transaccional.

**Resultado:** Mnemora puede ingerir fuentes y construir conocimiento verificable.

### P1 — Índices complementarios

- Chunk/FTS5.
- Outline.
- Summary.
- KnowledgeUnit.
- IndexManager.
- Recuperación hacia los chunks de origen.

**Resultado:** varias formas de consultar el mismo corpus.

### P2 — Solver y retrieval híbrido

- Retrieval Router.
- Consultas SPO y traversal.
- FTS5 + embeddings.
- RRF/MMR.
- Logical Form AST.
- Operadores Retrieval, Math, Deduce, Tool y Output.
- Evidencias y referencias en la salida.

**Resultado:** el harness puede resolver tareas con operaciones tipadas, no solamente generar texto.

### P3 — Learning Engine

- Registrar planes, retrievers, índices, costos, tiempos y resultados.
- Evaluación automatizada y feedback explícito.
- Ranking de estrategias.
- Recomendación de skills.
- Optimización de rutas de recuperación.
- Experimentos controlados y rollback de políticas.

**Resultado:** el sistema aprende qué procedimientos y rutas mejoran sus resultados.

### P4 — Optimización

- Resúmenes jerárquicos y comunidades.
- Indexación incremental.
- Recuperación adaptativa.
- Lotes paralelos con ChangeSets y commits serializados sobre SQLite.
- Compresión y retención de índices derivados.

**Resultado:** un cerebro que crece sin perder coherencia ni trazabilidad.

---

## 16. Criterios de aceptación y pruebas

No considerar terminada la integración por el hecho de que la extracción genere nodos.

### Ingesta

- La misma fuente no debe duplicarse tras reingestas idénticas.
- Una fuente editada crea versión nueva y no destruye la anterior.
- Cada KU debe apuntar a una fuente y ubicación.
- El extractor schema-free y el schema-constrained deben producir salidas válidas.
- El pipeline debe poder reanudarse tras una interrupción.
- Los subgrafos se consolidan sin perder evidencia.

### Grafo y schema

- Las relaciones deben respetar tipos y cardinalidades cuando el schema así lo exija.
- Los hechos contradictorios no se sobrescriben silenciosamente.
- Una relación puede tener múltiples evidencias.
- El cambio de schema debe ser versionado y auditable.

### Retrieval

- Debe ser posible recuperar por FTS5, por vector y por grafo.
- Debe poderse rastrear cada resultado a la fuente.
- RRF/MMR deben ser comparables con un baseline.
- El sistema debe poder indicar ausencia de evidencia.
- El retrieval adaptativo no debe cortar prematuramente si el resultado no satisface el objetivo.

### Solver

- El plan debe validar los nombres de operadores y argumentos.
- Las dependencias se resuelven antes de ejecutar pasos dependientes.
- Los operadores paralelos deben ser seguros.
- Los cálculos se ejecutan con límites de seguridad.
- La respuesta final debe conservar referencias.

### Aprendizaje

- No se actualizan estrategias con resultados sin evaluar.
- Se mide precisión/recall de retrieval y tasa de éxito de tarea.
- Las nuevas políticas se prueban contra baseline.
- Las políticas tienen versión y rollback.
- Se registra el costo de tokens, tiempo y herramientas.

---

## 17. Conclusión arquitectónica

KAG nos enseña que un cerebro de conocimiento no debe organizarse únicamente alrededor de un grafo. Debe conservar distintas representaciones del mismo conocimiento y seleccionar la más apropiada según la tarea.

Su aporte más valioso para Mnemora-Quipu se resume en cinco principios:

1. **Representación multiíndice:** chunk, outline, summary, tabla, pregunta atómica y unidad de conocimiento.
2. **Conocimiento alineado con schema:** extracción abierta para descubrir y extracción restringida para garantizar consistencia.
3. **Vinculación bidireccional entre conocimiento y evidencia:** cada hecho debe volver a su fuente.
4. **Razonamiento como programa lógico:** planificar y ejecutar operaciones tipadas para resolver tareas complejas.
5. **Recuperación híbrida y escalonada:** elegir rutas según la estructura de la consulta, su prioridad y el costo.

La decisión para Mnemora-Quipu:

- No instalar OpenSPG como requisito.
- No usar KAG como dependencia monolítica.
- Implementar sus patrones de Builder y Solver dentro de nuestra arquitectura.
- Utilizar SQLite como almacenamiento del Cognitive Core.
- Combinar Knowledge Units y cross-indexing de KAG con temporalidad y procedencia de Graphiti.
- Mantener Engram como memoria episódica.
- Utilizar LLM-Wiki como capa de conocimiento compilado.
- Añadir ML transversal para aprender qué índices, retrievers, planes y skills producen mejores resultados.

**KAG aporta cómo construir, indexar y razonar sobre conocimiento. Graphiti aporta cómo mantener los hechos y su historia. Engram aporta la memoria de las experiencias. Mnemora-Quipu debe integrar esas tres capacidades y añadir el aprendizaje adaptativo del harness.**

---

## 18. Referencias y rutas para continuar la inspección

### Repositorio y documentación pública

- KAG GitHub: https://github.com/OpenSPG/KAG
- README: https://github.com/OpenSPG/KAG/blob/master/README.md
- Release Notes 0.8: https://openspg.github.io/v2/blog/recent_posts/release_notes/0.8
- Paper KAG: https://arxiv.org/abs/2409.13731
- OpenSPG: https://github.com/OpenSPG/openspg

### Archivos del ZIP que conviene mantener abiertos durante la implementación

**Builder**
- `kag/builder/default_chain.py`
- `kag/builder/runner.py`
- `kag/builder/component/extractor/knowledge_unit_extractor.py`
- `kag/builder/component/extractor/schema_free_extractor.py`
- `kag/builder/component/extractor/schema_constraint_extractor.py`
- `kag/builder/component/extractor/summary_extractor.py`
- `kag/builder/component/extractor/outline_extractor.py`
- `kag/builder/component/extractor/atomic_query_extractor.py`
- `kag/builder/component/extractor/table_extractor.py`
- `kag/builder/component/writer/kg_writer.py`

**Indexación**
- `kag/indexer/kag_index.py`
- `kag/indexer/kag_index_manager.py`

**Solver**
- `kag/solver/main_solver.py`
- `kag/solver/planner/kag_static_planner.py`
- `kag/solver/planner/kag_iterative_planner.py`
- `kag/solver/planner/lf_kag_static_planner.py`
- `kag/solver/pipeline/kag_static_pipeline.py`
- `kag/solver/pipeline/kag_iterative_pipeline.py`
- `kag/solver/executor/retriever/kag_hybrid_retrieval_executor.py`
- `kag/solver/executor/deduce/kag_deduce_executor.py`
- `kag/solver/executor/math/py_based_math_executor.py`
- `kag/common/parser/logic_node_parser.py`

**OpenSPG / schema / graph**
- `knext/graph/client.py`
- `knext/schema/client.py`
- `knext/schema/model/spg_type.py`
- `knext/schema/model/relation.py`
- `kag/common/graphstore/graph_store.py`
- `kag/common/graphstore/neo4j_graph_store.py`
- `kag/common/graphstore/memory_graph.py`

### Nota de licencia

El repositorio declara Apache License 2.0. Antes de copiar o adaptar archivos concretos:
- Conservar los avisos de copyright/licencia aplicables.
- Revisar las condiciones de NOTICE si existieran en la versión que se adopte.
- Consultar `LEGAL.md`: indica que los comentarios originales en chino son los comentarios gobernantes cuando exista discrepancia con traducciones.
- Mantener un registro de los componentes inspirados, adaptados o copiados.

