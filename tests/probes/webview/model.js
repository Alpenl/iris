"use strict";

// A single unindexed, opaque triangle mesh. No URI resolver, extension,
// texture, recursive scene walk, external library or guest code is involved.
function decode(bytes) {
    function requireShape(condition) {
        if (!condition) throw new Error("invalid or unsupported GLB");
    }
    function single(items) {
        requireShape(Array.isArray(items) && items.length === 1);
        return items[0];
    }
    function fields(object, allowed) {
        const keys = allowed.split(" ");
        requireShape(object && Object.keys(object).length === keys.length &&
            keys.every(key => Object.prototype.hasOwnProperty.call(object, key)));
    }
    requireShape(bytes instanceof Uint8Array && bytes.length >= 32 && bytes.length <= 4096);
    const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const word = offset => data.getUint32(offset, true);
    requireShape(word(0) === 0x46546c67 && word(4) === 2 && word(8) === bytes.length);
    const end = 20 + word(12);
    requireShape(end % 4 === 0 && end + 8 <= bytes.length && word(16) === 0x4e4f534a);
    const length = word(end);
    requireShape(word(end + 4) === 0x004e4942 && end + 8 + length === bytes.length);
    const text = new TextDecoder("utf-8", {fatal: true}).decode(bytes.subarray(20, end)).trimEnd();
    const json = JSON.parse(text);
    // The controlled fixture uses canonical compact JSON. Reject ambiguity,
    // including duplicate keys, before accepting any resource declarations.
    requireShape(JSON.stringify(json) === text);
    fields(json, "accessors asset bufferViews buffers meshes nodes scene scenes");
    fields(json.asset, "version");
    requireShape(json.asset.version === "2.0" && json.scene === 0);
    const scene = single(json.scenes);
    const node = single(json.nodes);
    const mesh = single(json.meshes);
    const primitive = single(mesh.primitives);
    fields(scene, "nodes");
    fields(node, "mesh");
    fields(mesh, "primitives");
    fields(primitive, "attributes");
    fields(primitive.attributes, "POSITION");
    requireShape(single(scene.nodes) === 0 && node.mesh === 0 && primitive.attributes.POSITION === 0);
    const buffer = single(json.buffers);
    const view = single(json.bufferViews);
    const position = single(json.accessors);
    fields(buffer, "byteLength");
    fields(view, "buffer byteLength");
    fields(position, "bufferView componentType count max min type");
    requireShape(buffer.byteLength === length && view.byteLength === length && view.buffer === 0);
    requireShape(position.componentType === 5126 && position.type === "VEC3" && position.bufferView === 0);
    const count = position.count;
    requireShape(Number.isInteger(count) && count > 0 && count <= 96 && count % 3 === 0 && count * 12 === length);
    const min = [1, 1, 1];
    const max = [-1, -1, -1];
    const vertices = new Float32Array(3 * count);
    for (let i = 0; i < vertices.length; ++i) {
        const v = data.getFloat32(end + 8 + 4 * i, true);
        requireShape(Math.abs(v) <= 1);
        min[i % 3] = Math.min(min[i % 3], v);
        max[i % 3] = Math.max(max[i % 3], v);
        vertices[i] = v;
    }
    for (const [actual, declared] of [[min, position.min], [max, position.max]]) {
        requireShape(Array.isArray(declared) && declared.length === 3 && actual.every((x, i) => declared[i] === x));
    }
    return vertices;
}

if (typeof module !== "undefined") module.exports = {decode};
