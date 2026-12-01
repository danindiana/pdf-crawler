# Architecture Diagrams & Visualizations

Comprehensive system architecture, data flow, and process diagrams for the PDF Crawler project using Graphviz with dark background and neon color scheme.

## 📊 Diagram Overview

### 1. **System Architecture** (`system_architecture.dot`)

**Purpose:** High-level overview of all system components and their relationships.

**Layers:**
- **Input Layer** (Magenta 🔴): Configuration, URLs, logging settings
- **Orchestration Layer** (Cyan 🔵): Main orchestrator and task manager
- **Processing Layer** (Red 🔴): HTTP client, HTML parser, PDF validator
- **Data Layer** (Green 🟢): Queues, visited sets, result buffers
- **Output Layer** (Purple 🟣): JSON encoding and file writing
- **External Services** (Cyan 🔵): Web servers and file system

**Key Insights:**
- Shows complete data pipeline from input to output
- Illustrates component interactions and dependencies
- Demonstrates layered architecture for separation of concerns
- Includes feedback loops for URL queue processing

**View:** 
- PNG: `system_architecture.png` (176 KB)
- SVG: `system_architecture.svg` (25 KB)

---

### 2. **Data Flow Pipeline** (`data_flow.dot`)

**Purpose:** Detailed data transformation through the crawler pipeline.

**Stages:**
1. **Fetch** → HTTP request to web server
2. **Parse** → DOM tree construction
3. **Extract** → Link and URL identification
4. **Filter** → PDF pattern matching
5. **Validate** → PDF format verification
6. **Collect** → Result aggregation and deduplication
7. **Serialize** → JSON encoding
8. **Output** → File writing

**Data Types:**
- HTTP Response (Cyan)
- DOM/HTML (Cyan)
- PDF Metadata (Red)
- JSON Output (Purple)

**Decision Points:**
- Is URL new? (Track visited set)
- Is PDF valid? (Validation check)
- Depth within limit? (Recursion control)

**View:**
- PNG: `data_flow.png` (172 KB)
- SVG: `data_flow.svg` (20 KB)

---

### 3. **Async/Await Execution Model** (`async_execution.dot`)

**Purpose:** Explains Tokio's task scheduling and async execution.

**Timeline Visualization:**
- **T1**: Initial task spawn (all ready)
- **T2**: Await network I/O (CPU switches to other tasks)
- **T3**: Response received (concurrent execution visible)
- **T4**: Finalizing (mixed completion states)

**Key Concepts:**
- **Future Trait**: `Poll → Ready/Pending` state machine
- **.await Keyword**: Yields control when blocking
- **tokio::spawn**: Schedules new async task

**Advantages Highlighted:**
- ✓ Low memory overhead (vs OS threads)
- ✓ Efficient context switching (user-managed)
- ✓ Lock-free where possible (no mutex overhead)

**View:**
- PNG: `async_execution.png` (151 KB)
- SVG: `async_execution.svg` (24 KB)

---

### 4. **Component Interactions** (`component_interactions.dot`)

**Purpose:** Shows dependencies and communication patterns between modules.

**Main Components:**
- `main.rs` - Orchestrator (Cyan)
- `http_client.rs` - Async HTTP (Red)
- `html_parser.rs` - DOM Parsing (Red)
- `pdf_validator.rs` - PDF Check (Red)
- `models.rs` - Data Types (Green)
- `config.rs` - Settings (Green)
- `logger.rs` - Logging (Green)
- `output.rs` - JSON Write (Purple)

**Connection Types:**
- **Solid** (Green): Main data flow
- **Dashed** (Yellow): Type dependencies
- **Dotted** (Purple): Configuration usage

**Module Responsibilities:**
Each component box details its core responsibilities and dependencies.

**View:**
- PNG: `component_interactions.png` (145 KB)
- SVG: `component_interactions.svg` (26 KB)

---

### 5. **Project Fix Process** (`fix_process.dot`)

**Purpose:** Documents the diagnostic and fix process applied in session 2026-07-30_150405.

**Process Phases:**

1. **❌ Problem State** (Red 🔴)
   - Invalid Cargo edition
   - Empty src/ directory
   - Missing dependencies
   - Workspace conflicts
   - Abandoned temporary files

2. **🔍 Diagnostic Analysis** (Yellow 🟡)
   - Deep analysis of issues
   - Root cause identification
   - Documentation generation

3. **✅ Applied Fixes** (Green 🟢)
   - Cargo.toml corrections
   - main.rs creation
   - Workspace registration
   - Cleanup operations

4. **✔️ Verification Tests** (Cyan 🔵)
   - cargo check ✓ (30.52s)
   - cargo build ✓ (7.28s)
   - cargo run ✓ (successful execution)

5. **✨ Final Result** (Green 🟢)
   - All issues resolved
   - Project ready for development

6. **📚 Lessons Learned** (Purple 🟣)
   - Edition management
   - Dependency declaration
   - Workspace configuration
   - Starter code patterns
   - Documentation-first approach

**Metrics:**
- Issues Found: 5 (3 Critical, 2 Warnings)
- Issues Fixed: 5/5 (100%)
- Time to Fix: ~40 minutes

**View:**
- PNG: `fix_process.png` (193 KB)
- SVG: `fix_process.svg` (30 KB)

---

### 6. **Modular Workspace Architecture** (`modular_architecture.dot`)

**Purpose:** Zero-duplication crate layout after the performance refactoring across `pdf_downloader_rs` and `pdf_downloaderv2`.

**Highlights:**
- Shows all workspace binaries (`pdf_crawler`, `pdf_crawler_old`, `pdf_downloader` v2)
- Maps canonical shared modules (`state`, `pdf`, `utils`, `config`, `network`, `download`)
- Highlights hot-path optimizations (zero-copy `Cow` HTML sanitization, 256KB `BufWriter`, `FxDashMap`/`FxDashSet`, `Arc<InternalConfig>`)

**View:**
- PNG: `modular_architecture.png`
- SVG: `modular_architecture.svg`

---

### 7. **Zero-Allocation PDF Detection Pipeline** (`pdf_detection_pipeline.dot`)

**Purpose:** Decision flowchart showing how discovered URLs are classified with minimal network round-trips.

**Stages:**
1. **Static Asset Filter** → Immediately skips `.png`, `.jpg`, `.css`, `.js`, `.svg`, `.woff2`, etc. (0 RTT)
2. **Visited Deduplication** → Zero-alloc `FxDashSet<u64>` with `#fragment` stripping
3. **Fast PDF URL Match** → Zero-regex ASCII `.pdf` / `/pdf/` / `format=pdf` detection (0 RTT)
4. **Single-GET Recursion** → Same-host pages within `max_depth` fetched once for both HTML & dynamic PDFs
5. **Bounded Range Probe** → Streams `<= header_probe_bytes` via `resp.chunk()` with instant `Content-Type` short-circuiting

**View:**
- PNG: `pdf_detection_pipeline.png`
- SVG: `pdf_detection_pipeline.svg`

---

### 8. **Bounded Concurrency & Zero-Delay Shutdown** (`concurrency_lifecycle.dot`)

**Purpose:** Concurrency control, backpressure, and deterministic completion lifecycle.

**Highlights:**
- Dedicated `crawl_semaphore`, `check_semaphore`, and `buffer_unordered(concurrent_downloads)` stream
- Deadlock-free `mpsc::unbounded_channel` paired with `in_flight: AtomicUsize` + `InFlightGuard` + `Notify` (<10µs shutdown vs. legacy 90s idle hang)
- Graceful Ctrl+C `CancellationToken` integration

**View:**
- PNG: `concurrency_lifecycle.png`
- SVG: `concurrency_lifecycle.svg`

---

### 9. **Performance Refactoring Comparison** (`performance_refactor_comparison.dot`)

**Purpose:** Side-by-side Before vs. After benchmark visualization from session `1796082686_performance_refactor_20261130`.

**Measured Gains:**
- Recursive E2E Crawl: `>105,000 ms` → `85.86 ms` (`>1,222×` faster, `-89.1%` HTTP requests, `-72.3%` bytes)
- Single-Page E2E Crawl: `108.49 ms` → `7.57 ms` (`14.3×` faster)
- `PDFValidator`: `401.11 ms` → `6.91 ms` (`58.0×` faster)
- `LinkExtractor`: `158.37 ms` → `77.98 ms` (`2.03×` faster)
- `sanitize_filename`: `58.34 ms` → `18.60 ms` (`3.14×` faster)

**View:**
- PNG: `performance_refactor_comparison.png`
- SVG: `performance_refactor_comparison.svg`

---

## 🎨 Color Scheme Reference

### Neon Dark Theme

| Color | Hex Code | Usage |
|-------|----------|-------|
| Black (Background) | `#0a0e27` | Main canvas |
| Dark Navy | `#0f1430` | Cluster backgrounds |
| Very Dark Gray | `#1a1f3a` | Default nodes |
| Neon Green | `#00ff00` | Primary edges |
| Bright Cyan | `#00ffff` | Primary elements |
| Neon Magenta | `#ff00ff` | Configuration/Input |
| Neon Red | `#ff0066` | Processing components |
| Lime Green | `#00ff66` | Data structures |
| Neon Yellow | `#ffff00` | Highlights |

### Component Color Coding

- **Input/Configuration** → Magenta (#ff00ff)
- **Orchestration** → Cyan (#00ffff)
- **Processing** → Red (#ff0066)
- **Data Structures** → Lime (#00ff66)
- **Output** → Purple (#ff00ff)
- **External** → Cyan (#00ffff)

---

## 📐 Viewing Diagrams

### SVG Format (Recommended)
- Scalable: Zoom without quality loss
- Interactive: Click links, hover for tooltips
- File size: Smaller (20-30 KB)
- Browser compatible: Open directly in web browser
- Edit friendly: Text-based format

**Usage:**
```bash
# View in browser
open system_architecture.svg

# Include in HTML
<img src="diagrams/system_architecture.svg" />
```

### PNG Format (Raster)
- Universal: Compatible everywhere
- Faster loading: No rendering needed
- File size: Larger (145-193 KB)
- Print-friendly: Pre-rendered quality

**Usage:**
```bash
# View with image viewer
display system_architecture.png

# Include in Markdown
![System Architecture](diagrams/system_architecture.png)
```

---

## 🔧 Modifying Diagrams

### Generate new images from .dot files:

```bash
# Render single diagram
dot -Tpng system_architecture.dot -o system_architecture.png
dot -Tsvg system_architecture.dot -o system_architecture.svg

# Batch render all
for file in *.dot; do
    base="${file%.dot}"
    dot -Tpng "$file" -o "${base}.png"
    dot -Tsvg "$file" -o "${base}.svg"
done
```

### Edit .dot files:

```bash
# Edit source
vim system_architecture.dot

# Preview changes in real-time
dot -Tsvg system_architecture.dot -o system_architecture.svg && \
open system_architecture.svg
```

---

## 📚 Documentation Integration

Diagrams are referenced throughout:

1. **README.md** → System architecture overview
2. **Session Reports** → Fix process diagram
3. **Development Guide** → Component interactions
4. **Performance Analysis** → Async execution model

---

## 🎯 Quick Reference

**For understanding the system quickly:**
1. Start with `system_architecture.png`
2. Review `data_flow.png` for processing pipeline
3. Study `async_execution.png` for concurrency model
4. Check `component_interactions.png` for dependencies

**For understanding what was fixed:**
1. View `fix_process.png`
2. Read associated session documentation
3. Reference lesson details in main README

---

## 📊 File Statistics

| Diagram | PNG Size | SVG Size | Nodes | Edges |
|---------|----------|----------|-------|-------|
| System Architecture | 176 KB | 25 KB | 24 | 28 |
| Data Flow | 172 KB | 20 KB | 20 | 22 |
| Async Execution | 151 KB | 24 KB | 18 | 15 |
| Component Interactions | 145 KB | 26 KB | 16 | 22 |
| Fix Process | 193 KB | 30 KB | 28 | 35 |
| **Total** | **837 KB** | **125 KB** | **106** | **117** |

---

## 🚀 Future Enhancements

- [ ] Interactive HTML diagrams with zoom/pan
- [ ] Performance profiling diagrams
- [ ] Database schema diagrams
- [ ] Deployment architecture diagrams
- [ ] Load testing results visualization
- [ ] Timeline/Gantt charts for crawl progress

---

## 📝 Diagram Source Notes

**Tool:** Graphviz DOT Language  
**Version:** 2.43.0  
**Theme:** Dark Background + Neon Colors  
**Rendering:** Scalable Vector Graphics (SVG) & Portable Network Graphics (PNG)  
**Generated:** 2026-07-30  
**Updated:** Session 2026-07-30_150405

---

> Architecture visualized with precision | Diagrams speak louder than words

