// Builds a glTF binary (GLB) directly from an Open CASCADE XCAF document by tessellating each
// unique prototype part once and instancing it through the assembly's node tree.
//
// Unlike OCCT's built-in `RWGltf_CafWriter` (`doc.exportGLTF`), this avoids tessellating and
// serialising every face inside WebAssembly memory at once (which on large STEP assemblies adds
// ~700 MB to the WASM heap and crosses WebView2's 2 GB linear-memory limit).

import type { LabelTag, OcctKernel, ShapeHandle, XCAFDocument } from 'occt-wasm';

import { stepName } from './occt';

export interface XcafGlbOptions {
  linearDeflection: number;
  angularDeflection: number;
  /** Length scale applied to vertices and translations (0.001 for STEP mm → m, 1 for BREP). */
  scale: number;
}

interface ProtoGeom {
  posAcc: number;
  normAcc: number | undefined;
  idxAcc: number;
  color: [number, number, number] | null;
}

interface GltfNode {
  name?: string;
  children?: number[];
  mesh?: number;
  matrix?: number[];
}

interface GltfPrimitive {
  attributes: { POSITION: number; NORMAL?: number };
  indices: number;
  material?: number;
}

interface GltfAccessor {
  bufferView: number;
  componentType: number;
  count: number;
  type: 'VEC3' | 'SCALAR';
  min?: [number, number, number];
  max?: [number, number, number];
}

interface GltfBufferView {
  buffer: 0;
  byteOffset: number;
  byteLength: number;
  target: number;
}

interface GltfMaterial {
  pbrMetallicRoughness: {
    baseColorFactor: [number, number, number, number];
    metallicFactor: number;
    roughnessFactor: number;
  };
  doubleSided: boolean;
}

const ARRAY_BUFFER = 34962;
const ELEMENT_ARRAY_BUFFER = 34963;
const UNSIGNED_SHORT = 5123;
const UNSIGNED_INT = 5125;
const FLOAT = 5126;

/** Converts OCCT's 3×4 row-major placement matrix to a glTF 4×4 column-major matrix, or undefined if identity. */
function toGltfMatrix(loc: number[] | null, scale: number): number[] | undefined {
  if (!loc || loc.length !== 12) return undefined;
  const [r00, r01, r02, tx, r10, r11, r12, ty, r20, r21, r22, tz] = loc;
  if (
    r00 === 1 &&
    r01 === 0 &&
    r02 === 0 &&
    tx === 0 &&
    r10 === 0 &&
    r11 === 1 &&
    r12 === 0 &&
    ty === 0 &&
    r20 === 0 &&
    r21 === 0 &&
    r22 === 1 &&
    tz === 0
  ) {
    return undefined;
  }
  return [r00, r10, r20, 0, r01, r11, r21, 0, r02, r12, r22, 0, tx * scale, ty * scale, tz * scale, 1];
}

export function xcafToGlb(kernel: OcctKernel, doc: XCAFDocument, opts: XcafGlbOptions): ArrayBuffer {
  const { linearDeflection, angularDeflection, scale } = opts;
  const nodes: GltfNode[] = [];
  const meshes: { primitives: GltfPrimitive[] }[] = [];
  const accessors: GltfAccessor[] = [];
  const bufferViews: GltfBufferView[] = [];
  const materials: GltfMaterial[] = [];
  const matByKey = new Map<string, number>();
  const binChunks: Uint8Array[] = [];
  let binLen = 0;

  const pushBin = (bytes: Uint8Array): number => {
    const pad = (4 - (binLen % 4)) % 4;
    if (pad) {
      binChunks.push(new Uint8Array(pad));
      binLen += pad;
    }
    const byteOffset = binLen;
    binChunks.push(bytes);
    binLen += bytes.byteLength;
    return byteOffset;
  };

  const materialFor = (color: [number, number, number] | null): number | undefined => {
    if (!color) return undefined;
    const key = color.map((c) => Math.round(c * 255)).join(',');
    let idx = matByKey.get(key);
    if (idx === undefined) {
      idx = materials.length;
      materials.push({
        pbrMetallicRoughness: {
          baseColorFactor: [color[0], color[1], color[2], 1],
          metallicFactor: 0.1,
          roughnessFactor: 0.6,
        },
        doubleSided: true,
      });
      matByKey.set(key, idx);
    }
    return idx;
  };

  const protoGeom = new Map<LabelTag, ProtoGeom | null>();
  const getProtoGeom = (label: LabelTag, shapeHandle: ShapeHandle | null, hasColor: boolean, color: [number, number, number]): ProtoGeom | null => {
    if (protoGeom.has(label)) return protoGeom.get(label) ?? null;
    let result: ProtoGeom | null = null;
    if (shapeHandle) {
      try {
        const m = kernel.tessellate(shapeHandle, { linearDeflection, angularDeflection });
        if (m.vertexCount > 0 && m.triangleCount > 0) {
          const pos = new Float32Array(m.positions.length);
          let minX = Infinity;
          let minY = Infinity;
          let minZ = Infinity;
          let maxX = -Infinity;
          let maxY = -Infinity;
          let maxZ = -Infinity;
          for (let i = 0; i < m.positions.length; i += 3) {
            const x = m.positions[i] * scale;
            const y = m.positions[i + 1] * scale;
            const z = m.positions[i + 2] * scale;
            pos[i] = x;
            pos[i + 1] = y;
            pos[i + 2] = z;
            if (x < minX) minX = x;
            if (x > maxX) maxX = x;
            if (y < minY) minY = y;
            if (y > maxY) maxY = y;
            if (z < minZ) minZ = z;
            if (z > maxZ) maxZ = z;
          }
          const posOff = pushBin(new Uint8Array(pos.buffer));
          const posBv = bufferViews.length;
          bufferViews.push({ buffer: 0, byteOffset: posOff, byteLength: pos.byteLength, target: ARRAY_BUFFER });
          const posAcc = accessors.length;
          accessors.push({
            bufferView: posBv,
            componentType: FLOAT,
            count: m.vertexCount,
            type: 'VEC3',
            min: [minX, minY, minZ],
            max: [maxX, maxY, maxZ],
          });

          let normAcc: number | undefined;
          if (m.normals && m.normals.length === m.positions.length) {
            const norm = new Float32Array(m.normals);
            const normOff = pushBin(new Uint8Array(norm.buffer));
            const normBv = bufferViews.length;
            bufferViews.push({ buffer: 0, byteOffset: normOff, byteLength: norm.byteLength, target: ARRAY_BUFFER });
            normAcc = accessors.length;
            accessors.push({ bufferView: normBv, componentType: FLOAT, count: m.vertexCount, type: 'VEC3' });
          }

          const useU16 = m.vertexCount <= 65535;
          const idxArr = useU16 ? new Uint16Array(m.indices) : new Uint32Array(m.indices);
          const idxOff = pushBin(new Uint8Array(idxArr.buffer));
          const idxBv = bufferViews.length;
          bufferViews.push({ buffer: 0, byteOffset: idxOff, byteLength: idxArr.byteLength, target: ELEMENT_ARRAY_BUFFER });
          const idxAcc = accessors.length;
          accessors.push({
            bufferView: idxBv,
            componentType: useU16 ? UNSIGNED_SHORT : UNSIGNED_INT,
            count: idxArr.length,
            type: 'SCALAR',
          });

          result = { posAcc, normAcc, idxAcc, color: hasColor ? color : null };
        }
      } catch {
        /* empty or untessellatable shape */
      }
    }
    protoGeom.set(label, result);
    return result;
  };

  const meshCache = new Map<string, number>();
  const getMesh = (label: LabelTag, geom: ProtoGeom, color: [number, number, number] | null): number => {
    const matIdx = materialFor(color ?? geom.color);
    const key = `${label}:${matIdx ?? -1}`;
    let meshIdx = meshCache.get(key);
    if (meshIdx === undefined) {
      const attributes: GltfPrimitive['attributes'] = { POSITION: geom.posAcc };
      if (geom.normAcc !== undefined) attributes.NORMAL = geom.normAcc;
      const prim: GltfPrimitive = { attributes, indices: geom.idxAcc };
      if (matIdx !== undefined) prim.material = matIdx;
      meshIdx = meshes.length;
      meshes.push({ primitives: [prim] });
      meshCache.set(key, meshIdx);
    }
    return meshIdx;
  };

  const buildNode = (
    label: LabelTag,
    overrideName: string,
    overrideColor: [number, number, number] | null,
    loc: number[] | null,
  ): number | null => {
    const info = doc.getLabelInfo(label);
    try {
      const ownName = stepName(info.name);
      const name = overrideName && !/^NAUO\d+$/i.test(overrideName) ? overrideName : ownName || overrideName;
      const effColor: [number, number, number] | null = overrideColor ?? (info.hasColor ? info.color : null);
      const children = doc.getChildren(label);
      const matrix = toGltfMatrix(loc, scale);

      if (children.length > 0) {
        const childNodes: number[] = [];
        for (const child of children) {
          const ci = doc.getLabelInfo(child);
          if (ci.shapeHandle) kernel.release(ci.shapeHandle);
          const target = ci.isComponent ? doc.getReferredLabel(child) : null;
          if (target === null) continue;
          const cLoc = doc.getLocation(child);
          const cName = stepName(ci.name);
          const cColor: [number, number, number] | null = ci.hasColor ? ci.color : effColor;
          const idx = buildNode(target, cName, cColor, cLoc);
          if (idx !== null) childNodes.push(idx);
        }
        if (childNodes.length === 0) return null;
        const node: GltfNode = { children: childNodes };
        if (name) node.name = name;
        if (matrix) node.matrix = matrix;
        const idx = nodes.length;
        nodes.push(node);
        return idx;
      }

      const geom = getProtoGeom(label, info.shapeHandle, info.hasColor, info.color);
      if (!geom) return null;
      const meshIdx = getMesh(label, geom, effColor);
      const node: GltfNode = { mesh: meshIdx };
      if (name) node.name = name;
      if (matrix) node.matrix = matrix;
      const idx = nodes.length;
      nodes.push(node);
      return idx;
    } finally {
      if (info.shapeHandle) kernel.release(info.shapeHandle);
    }
  };

  const sceneNodes: number[] = [];
  for (const root of doc.getRoots()) {
    const idx = buildNode(root, '', null, null);
    if (idx !== null) sceneNodes.push(idx);
  }

  const binPad = (4 - (binLen % 4)) % 4;
  if (binPad) {
    binChunks.push(new Uint8Array(binPad));
    binLen += binPad;
  }

  const gltf = {
    asset: { version: '2.0', generator: 'OmniLook' },
    scene: 0,
    scenes: [{ nodes: sceneNodes }],
    nodes,
    meshes,
    accessors,
    bufferViews,
    ...(binLen > 0 ? { buffers: [{ byteLength: binLen }] } : {}),
    ...(materials.length ? { materials } : {}),
  };

  const jsonBytes = new TextEncoder().encode(JSON.stringify(gltf));
  const jsonPad = (4 - (jsonBytes.byteLength % 4)) % 4;
  const jsonChunkLen = jsonBytes.byteLength + jsonPad;
  const binChunkHeader = binLen > 0 ? 8 : 0;
  const totalLen = 12 + 8 + jsonChunkLen + binChunkHeader + binLen;
  const out = new ArrayBuffer(totalLen);
  const dv = new DataView(out);
  const u8 = new Uint8Array(out);

  dv.setUint32(0, 0x46546c67, true); // 'glTF'
  dv.setUint32(4, 2, true);
  dv.setUint32(8, totalLen, true);

  dv.setUint32(12, jsonChunkLen, true);
  dv.setUint32(16, 0x4e4f534a, true); // 'JSON'
  u8.set(jsonBytes, 20);
  u8.fill(0x20, 20 + jsonBytes.byteLength, 20 + jsonChunkLen);

  if (binLen > 0) {
    const binHeaderOff = 20 + jsonChunkLen;
    dv.setUint32(binHeaderOff, binLen, true);
    dv.setUint32(binHeaderOff + 4, 0x004e4942, true); // 'BIN\0'
    let off = binHeaderOff + 8;
    for (const c of binChunks) {
      u8.set(c, off);
      off += c.byteLength;
    }
  }
  return out;
}
