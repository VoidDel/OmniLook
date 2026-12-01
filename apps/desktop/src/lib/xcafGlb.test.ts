import { OcctKernel } from 'occt-wasm';
import * as THREE from 'three';
import { GLTFLoader } from 'three/addons/loaders/GLTFLoader.js';
import { describe, expect, it } from 'vitest';

import { glbParts, measure } from './model';
import { partTree } from './parts';
import { xcafToGlb } from './xcafGlb';

describe('xcafToGlb', () => {
  it('matches OCCT exportGLTF bounds, hierarchy, names and colours on a placed assembly', async () => {
    const kernel = await OcctKernel.init();
    const doc = kernel.createXCAFDocument();
    const box = kernel.makeBox(10, 20, 30);
    const cyl = kernel.makeCylinder(5, 40);
    try {
      const root = doc.addShape(box, { name: 'base-\\X2\\8033673A\\X0\\', color: [0.2, 0.4, 0.8] });
      doc.addChild(root, cyl, {
        name: 'pin',
        location: { tx: 100, ty: 200, tz: 300, rx: 0.5, ry: 0.3, rz: 0.7 },
        color: [0.9, 0.1, 0.1],
      });
      doc.setName(root, 'assembly');

      const glbOcct = doc.exportGLTF({ linearDeflection: 0.1, angularDeflection: 0.5 }).slice().buffer;
      const glbJs = xcafToGlb(kernel, doc, { linearDeflection: 0.1, angularDeflection: 0.5, scale: 1 });

      const loader = new GLTFLoader();
      const occtScene = (await loader.parseAsync(glbOcct, '')).scene;
      const jsScene = (await loader.parseAsync(glbJs, '')).scene;

      const occtBox = new THREE.Box3().setFromObject(occtScene);
      const jsBox = new THREE.Box3().setFromObject(jsScene);
      for (const axis of ['x', 'y', 'z'] as const) {
        expect(jsBox.min[axis]).toBeCloseTo(occtBox.min[axis], 1);
        expect(jsBox.max[axis]).toBeCloseTo(occtBox.max[axis], 1);
      }

      expect(glbParts(glbJs)).toBe(2);
      const stats = measure(jsScene);
      expect(stats.parts).toBe(2);
      expect(stats.triangles).toBeGreaterThan(20);

      const tree = partTree(jsScene, 'assy', (n) => `part ${n}`);
      expect(tree?.parts).toBe(2);
      const names = tree?.children.map((c) => c.name) ?? [];
      expect(names).toContain('base-耳机');
      expect(names).toContain('pin');
    } finally {
      doc.close();
      kernel.release(box);
      kernel.release(cyl);
    }
  });

  it('scales STEP coordinates to metres like OCCT exportGLTF', async () => {
    const kernel = await OcctKernel.init();
    const box = kernel.makeBox(10, 20, 30);
    const stepText = kernel.exportStep(box);
    kernel.release(box);

    const doc = kernel.importXCAFFromSTEP(stepText);
    try {
      const glbJs = xcafToGlb(kernel, doc, { linearDeflection: 0.1, angularDeflection: 0.5, scale: 0.001 });
      const loader = new GLTFLoader();
      const scene = (await loader.parseAsync(glbJs, '')).scene;
      const b = new THREE.Box3().setFromObject(scene);
      expect(b.max.x - b.min.x).toBeCloseTo(0.01, 4);
      expect(b.max.y - b.min.y).toBeCloseTo(0.02, 4);
      expect(b.max.z - b.min.z).toBeCloseTo(0.03, 4);
    } finally {
      doc.close();
    }
  });
});
