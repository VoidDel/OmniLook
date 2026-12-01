// STEP and BREP models read with Open CASCADE (occt-wasm: OCCT 8 in WebAssembly, LGPL-2.1) off
// the page's thread, and handed back as a glTF binary (GLB) with the assembly's parts, names and
// colours: the page draws it as it draws any glTF. A large assembly takes half a minute.

import { type LabelTag, OcctKernel, type XCAFDocument } from 'occt-wasm';

import { type OcctFormat, type OcctRequest, type OcctResponse, stepName } from './occt';
import { xcafToGlb } from './xcafGlb';

/** How finely surfaces are cut into triangles, as a share of the model's size. */
const DEFLECTION = 0.0004;
/** Above this size, build the GLB directly in JS per unique prototype to avoid RWGltf_CafWriter's per-face explosion and WASM OOM. */
const LOW_MEM_GLB_BYTES = 8 << 20;

async function fetchWasmBytes(url: string): Promise<ArrayBuffer> {
  const r = await fetch(url);
  if (!r.ok) throw new Error(`WASM HTTP ${r.status}`);
  return r.arrayBuffer();
}

async function fetchModelText(url: string): Promise<{ text: string; byteLength: number }> {
  const r = await fetch(url);
  if (!r.ok) throw new Error(`HTTP ${r.status}`);
  const file = await r.arrayBuffer();
  const byteLength = file.byteLength;
  // Both formats are text; STEP names are ASCII (non-ASCII written as \X2\ escapes).
  return { text: new TextDecoder('latin1').decode(file), byteLength };
}

function importDocument(kernel: OcctKernel, format: OcctFormat, text: string): XCAFDocument {
  if (format === 'step') return kernel.importXCAFFromSTEP(text);
  const doc = kernel.createXCAFDocument();
  const shape = kernel.fromBREP(text);
  try {
    doc.addShape(shape);
  } finally {
    kernel.release(shape);
  }
  return doc;
}

function measureSize(kernel: OcctKernel, doc: XCAFDocument): number {
  let size = 0;
  for (const root of doc.getRoots()) {
    const info = doc.getLabelInfo(root);
    if (!info.shapeHandle) continue;
    try {
      // Loose (from control hulls): a quick measure, which is all the deflection needs.
      const b = kernel.getBoundingBox(info.shapeHandle, { precise: false });
      size = Math.max(size, Math.hypot(b.xmax - b.xmin, b.ymax - b.ymin, b.zmax - b.zmin));
    } catch {
      /* an empty root */
    } finally {
      kernel.release(info.shapeHandle);
    }
  }
  return size;
}

function renameLabels(kernel: OcctKernel, doc: XCAFDocument): void {
  // Placed parts are named by their placement, which STEP exporters often leave as
  // `NAUO12` (the occurrence's entity): such names give way to the part's own.
  // Names with characters beyond ASCII come escaped (`\X2\8033673A\X0\`, or with the
  // backslashes turned to `_`): written out.
  const seen = new Set<LabelTag>();
  const tidy = (label: LabelTag, name: string) => {
    const plain = stepName(name);
    if (plain !== name) doc.setName(label, plain);
    return plain;
  };
  const rename = (label: LabelTag) => {
    if (seen.has(label)) return;
    seen.add(label);
    const li = doc.getLabelInfo(label);
    if (li.shapeHandle) kernel.release(li.shapeHandle);
    tidy(label, li.name);
    for (const child of doc.getChildren(label)) {
      const info = doc.getLabelInfo(child);
      if (info.shapeHandle) kernel.release(info.shapeHandle);
      const target = info.isComponent ? doc.getReferredLabel(child) : null;
      if (target === null) continue;
      const ti = doc.getLabelInfo(target);
      if (ti.shapeHandle) kernel.release(ti.shapeHandle);
      const own = tidy(target, ti.name);
      if (own && (!info.name || /^NAUO\d+$/i.test(info.name))) doc.setName(child, own);
      else tidy(child, info.name);
      rename(target);
    }
  };
  for (const root of doc.getRoots()) rename(root);
}

function exportLowMem(kernel: OcctKernel, doc: XCAFDocument, format: OcctFormat): ArrayBuffer {
  const size = measureSize(kernel, doc);
  const linearDeflection = size > 0 ? size * DEFLECTION : 0.1;
  const scale = format === 'step' ? 0.001 : 1;
  return xcafToGlb(kernel, doc, { linearDeflection, angularDeflection: 0.5, scale });
}

self.onmessage = async (e: MessageEvent<OcctRequest>) => {
  const { url, format, wasm } = e.data;
  try {
    const [wasmBytes, firstLoaded] = await Promise.all([fetchWasmBytes(wasm), fetchModelText(url)]);
    let loaded: { text: string; byteLength: number } | null = firstLoaded;
    let kernel: OcctKernel | null = await OcctKernel.init({ wasm: wasmBytes });
    const { byteLength } = loaded;
    const doc = importDocument(kernel, format, loaded.text);
    // Drop the decoded text so V8 can reclaim it before tessellation.
    loaded = null;

    let bytes: ArrayBuffer;
    if (byteLength >= LOW_MEM_GLB_BYTES) {
      bytes = exportLowMem(kernel, doc, format);
      doc.close();
    } else {
      renameLabels(kernel, doc);
      const size = measureSize(kernel, doc);
      const linearDeflection = size > 0 ? size * DEFLECTION : 0.1;
      try {
        const glb = doc.exportGLTF({ linearDeflection, angularDeflection: 0.5 });
        doc.close();
        bytes = glb.slice().buffer;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        if (!/memory access out of bounds|out of memory/i.test(msg)) {
          try {
            doc.close();
          } catch {
            /* ignore close failure after trap */
          }
          throw err;
        }
        // WASM hit its memory limit inside RWGltf_CafWriter; retry in a fresh instance with the low-memory builder.
        kernel = null;
        const [freshKernel, freshLoaded] = await Promise.all([OcctKernel.init({ wasm: wasmBytes }), fetchModelText(url)]);
        const freshDoc = importDocument(freshKernel, format, freshLoaded.text);
        freshLoaded.text = '';
        bytes = exportLowMem(freshKernel, freshDoc, format);
        freshDoc.close();
      }
    }

    const out: OcctResponse = { ok: true, glb: bytes };
    (self as unknown as Worker).postMessage(out, [bytes]);
  } catch (err) {
    const out: OcctResponse = { ok: false, error: err instanceof Error ? err.message : String(err) };
    (self as unknown as Worker).postMessage(out);
  }
};
