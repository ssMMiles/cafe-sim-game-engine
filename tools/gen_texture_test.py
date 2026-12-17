#!/usr/bin/env python3
"""Texture test: four original tiling detail textures and two test models.

Writes
  assets/cafe-sim/textures/detail/{wood,plaster,metal,fabric}.png
      256 px, seamless, near-white (multiplied over a material's colour, so
      one wood grain serves every wood colour).
  (both models embed copies of the PNGs, so each texture keeps its own sampler)
  assets/cafe-sim/meshes/Cafe_Textured.glb
      a copy of Cafe.glb with the textures on its materials and box-projected
      UVs (1 tile per metre). Cafe.glb itself is untouched.
  assets/cafe-sim/meshes/Texture_Swatches.glb
      the four textures on 1 m cubes: front row smooth (linear filtering),
      back row crisp (nearest), to compare the two looks side by side.

Everything is generated here from noise and maths, nothing downloaded.
Run from the repo root: python3 tools/gen_texture_test.py
"""

import json
import struct
from pathlib import Path

import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
TEX_DIR = ROOT / "assets/cafe-sim/textures/detail"
MESH_DIR = ROOT / "assets/cafe-sim/meshes"
SIZE = 256
RNG = np.random.default_rng(20261212)

# How dark the darkest texel may get, in sRGB. 1.0 = untouched colour. The
# pattern only multiplies the base colour after the toon bands are chosen, so
# it can't push a surface into another band; it just has to stay subtle.
FLOOR = {"wood": 0.74, "plaster": 0.84, "metal": 0.80, "fabric": 0.80}


# --- seamless noise -------------------------------------------------------

def periodic_noise(size, scale, stretch=(1.0, 1.0)):
    """White noise low-passed in the frequency domain: tiles by construction.

    `scale` is the feature size in pixels, `stretch` elongates features along
    (x, y), e.g. (8, 1) for grain running horizontally."""
    white = RNG.standard_normal((size, size))
    fy = np.fft.fftfreq(size)[:, None] * stretch[1]
    fx = np.fft.fftfreq(size)[None, :] * stretch[0]
    falloff = np.exp(-((fx**2 + fy**2) * (scale**2)) * 4.0)
    out = np.real(np.fft.ifft2(np.fft.fft2(white) * falloff))
    out -= out.min()
    return out / max(out.max(), 1e-9)


def fbm(size, scales, stretch=(1.0, 1.0)):
    total = np.zeros((size, size))
    weight = 0.0
    for i, s in enumerate(scales):
        w = 0.55**i
        total += periodic_noise(size, s, stretch) * w
        weight += w
    return total / weight


def to_range(pattern, name):
    """Map a 0..1 pattern (1 = clean) to [FLOOR, 1] and return 8-bit RGB."""
    # Stretch to the full 0..1 range first (ignoring outliers), so FLOOR alone
    # decides the contrast.
    lo, hi = np.percentile(pattern, [1.0, 99.5])
    p = np.clip((pattern - lo) / max(hi - lo, 1e-9), 0.0, 1.0)
    v = FLOOR[name] + (1.0 - FLOOR[name]) * p
    rgb = np.repeat((v * 255.0 + 0.5).astype(np.uint8)[:, :, None], 3, axis=2)
    return rgb


# --- the four patterns ----------------------------------------------------

def plaster():
    base = fbm(SIZE, [24, 10, 4])
    base = 0.55 + 0.45 * base
    # Sparse pits and flecks.
    flecks = periodic_noise(SIZE, 1.2)
    base[flecks < 0.18] *= 0.75
    return to_range(base, "plaster")


def wood():
    planks = 4  # boards across one tile (25 cm each at 1 tile per metre)
    y = np.arange(SIZE)[:, None] * np.ones((1, SIZE))
    x = np.ones((SIZE, 1)) * np.arange(SIZE)[None, :]
    board = (y * planks // SIZE).astype(int)
    # Grain: long streaks along x, plus growth rings bent by low noise.
    grain = fbm(SIZE, [6, 2.5], stretch=(0.08, 1.0))
    warp = periodic_noise(SIZE, 30)
    rings = 0.5 + 0.5 * np.sin((y / SIZE * planks * 6.0 + warp * 3.0) * 2 * np.pi)
    pattern = 0.55 + 0.30 * grain + 0.15 * rings
    # Each board a slightly different tone.
    tones = RNG.uniform(0.85, 1.0, planks)
    pattern *= tones[board]
    # Dark seam between boards, and one butt joint per board at a random x.
    seam = (y % (SIZE // planks)) < 2
    pattern[seam] *= 0.45
    for b in range(planks):
        cut = RNG.integers(0, SIZE)
        rows = (board == b) & (np.abs(((x - cut + SIZE // 2) % SIZE) - SIZE // 2) < 1)
        pattern[rows] *= 0.5
    return to_range(pattern / pattern.max(), "wood")


def metal():
    brushed = fbm(SIZE, [3, 1.5], stretch=(0.02, 1.0))
    pattern = 0.7 + 0.3 * brushed
    # A few scuffs: soft dark blotches, and thin diagonal scratches.
    blotch = periodic_noise(SIZE, 18)
    pattern *= 1.0 - 0.25 * np.clip((blotch - 0.7) / 0.3, 0, 1)
    for _ in range(14):
        x0, y0 = RNG.integers(0, SIZE, 2)
        length = RNG.integers(20, 70)
        angle = RNG.uniform(-0.6, 0.6)
        for t in range(length):
            xs = int(x0 + t * np.cos(angle)) % SIZE
            ys = int(y0 + t * np.sin(angle)) % SIZE
            pattern[ys, xs] *= 0.8
    return to_range(pattern, "metal")


def fabric():
    threads = 32  # threads per tile in each direction
    y = np.arange(SIZE)[:, None] / SIZE * threads
    x = np.arange(SIZE)[None, :] / SIZE * threads
    # Plain weave: warp over weft on alternate cells.
    over = ((np.floor(x) + np.floor(y)) % 2) == 0
    warp_shade = 0.5 + 0.5 * np.cos((x % 1.0 - 0.5) * np.pi)  # round thread
    weft_shade = 0.5 + 0.5 * np.cos((y % 1.0 - 0.5) * np.pi)
    pattern = np.where(over, warp_shade, weft_shade)
    pattern = 0.6 + 0.4 * pattern
    pattern *= 0.85 + 0.15 * fbm(SIZE, [20, 6])
    return to_range(pattern, "fabric")


TEXTURES = {"wood": wood, "plaster": plaster, "metal": metal, "fabric": fabric}


# --- glb helpers ----------------------------------------------------------

def read_glb(path):
    data = path.read_bytes()
    jlen = struct.unpack_from("<I", data, 12)[0]
    doc = json.loads(data[20:20 + jlen])
    blen = struct.unpack_from("<I", data, 20 + jlen)[0]
    binary = bytearray(data[28 + jlen:28 + jlen + blen])
    return doc, binary


def write_glb(path, doc, binary):
    while len(binary) % 4:
        binary.append(0)
    doc["buffers"] = [{"byteLength": len(binary)}]
    js = json.dumps(doc, separators=(",", ":")).encode()
    js += b" " * ((4 - len(js) % 4) % 4)
    out = struct.pack("<III", 0x46546C67, 2, 12 + 8 + len(js) + 8 + len(binary))
    out += struct.pack("<II", len(js), 0x4E4F534A) + js
    out += struct.pack("<II", len(binary), 0x004E4942) + bytes(binary)
    path.write_bytes(out)


def read_accessor(doc, binary, index):
    acc = doc["accessors"][index]
    view = doc["bufferViews"][acc["bufferView"]]
    comps = {"SCALAR": 1, "VEC2": 2, "VEC3": 3, "VEC4": 4}[acc["type"]]
    dtype = {5126: np.float32, 5125: np.uint32, 5123: np.uint16, 5121: np.uint8}[acc["componentType"]]
    start = view.get("byteOffset", 0) + acc.get("byteOffset", 0)
    stride = view.get("byteStride", 0)
    item = np.dtype(dtype).itemsize * comps
    if stride and stride != item:
        raw = np.frombuffer(binary, np.uint8, acc["count"] * stride, start).reshape(-1, stride)[:, :item]
        return np.frombuffer(raw.tobytes(), dtype).reshape(acc["count"], comps).copy()
    return np.frombuffer(binary, dtype, acc["count"] * comps, start).reshape(acc["count"], comps).copy()


def add_accessor(doc, binary, array, kind, target=None):
    while len(binary) % 4:
        binary.append(0)
    array = np.ascontiguousarray(array)
    view = {"buffer": 0, "byteOffset": len(binary), "byteLength": array.nbytes}
    if target:
        view["target"] = target
    binary.extend(array.tobytes())
    doc["bufferViews"].append(view)
    comp = {np.float32: 5126, np.uint32: 5125, np.uint16: 5123}[array.dtype.type]
    acc = {"bufferView": len(doc["bufferViews"]) - 1, "componentType": comp,
           "count": len(array), "type": kind}
    if kind == "VEC3":
        acc["min"] = array.min(axis=0).tolist()
        acc["max"] = array.max(axis=0).tolist()
    doc["accessors"].append(acc)
    return len(doc["accessors"]) - 1


def box_uvs(positions, normals, tiles_per_metre=1.0, along=None):
    """Planar UVs from the dominant normal axis, in world metres.

    `along` rotates the u axis to world Z instead of X on horizontal faces
    (so floor boards can run either way)."""
    n = np.abs(normals)
    axis = np.argmax(n, axis=1)
    p = positions * tiles_per_metre
    u = np.where(axis == 0, p[:, 2], p[:, 0])
    v = np.where(axis == 1, p[:, 2], -p[:, 1])
    if along == "z":
        flip = axis == 1
        u, v = np.where(flip, p[:, 2], u), np.where(flip, p[:, 0], v)
    return np.stack([u, v], axis=1).astype(np.float32)


def add_texture_refs(doc, binary, filters):
    """One glTF texture per (name, filter), each image embedded in the glb.

    Embedded, not an external uri: bevy loads an external image once per
    path, so two samplers on one file would quietly share the first one."""
    doc["images"] = []
    for name in TEXTURES:
        while len(binary) % 4:
            binary.append(0)
        png = (TEX_DIR / f"{name}.png").read_bytes()
        doc["bufferViews"].append({"buffer": 0, "byteOffset": len(binary), "byteLength": len(png)})
        binary.extend(png)
        doc["images"].append({"name": name, "mimeType": "image/png",
                              "bufferView": len(doc["bufferViews"]) - 1})
    index = {}
    # 9729 LINEAR, 9728 NEAREST; 10497 REPEAT.
    doc["samplers"] = [
        {"magFilter": 9729, "minFilter": 9729, "wrapS": 10497, "wrapT": 10497},
        {"magFilter": 9728, "minFilter": 9728, "wrapS": 10497, "wrapT": 10497},
    ]
    doc["textures"] = []
    for f in filters:
        for i, name in enumerate(TEXTURES):
            doc["textures"].append({"source": i, "sampler": 0 if f == "linear" else 1})
            index[(name, f)] = len(doc["textures"]) - 1
    return index


# --- the two models -------------------------------------------------------

# Which detail texture each of Cafe.glb's materials wears. Leaves stay plain.
CAFE_MAP = {
    "Plaster": "plaster",
    "Plaster Shade": "plaster",
    "Cream": "fabric",   # the awning
    "Brown": "wood",
    "Wood Dark": "wood",
    "Stone": "plaster",
}


def textured_cafe():
    doc, binary = read_glb(MESH_DIR / "Cafe.glb")
    tex = add_texture_refs(doc, binary, ["linear"])
    for mat in doc["materials"]:
        name = CAFE_MAP.get(mat["name"])
        if name:
            mat.setdefault("pbrMetallicRoughness", {})["baseColorTexture"] = {"index": tex[(name, "linear")]}
    for mesh in doc["meshes"]:
        for prim in mesh["primitives"]:
            attrs = prim["attributes"]
            pos = read_accessor(doc, binary, attrs["POSITION"])
            nrm = read_accessor(doc, binary, attrs["NORMAL"])
            # The floor gets boards (wood), and runs them along Z.
            if mesh["name"] == "Floor":
                floor = {"name": "Floor Boards", "pbrMetallicRoughness": dict(
                    doc["materials"][prim["material"]]["pbrMetallicRoughness"],
                    baseColorTexture={"index": tex[("wood", "linear")]})}
                doc["materials"].append(floor)
                prim["material"] = len(doc["materials"]) - 1
                uv = box_uvs(pos, nrm, along="z")
            else:
                uv = box_uvs(pos, nrm)
            attrs["TEXCOORD_0"] = add_accessor(doc, binary, uv, "VEC2", 34962)
    write_glb(MESH_DIR / "Cafe_Textured.glb", doc, binary)


SWATCH_COLOURS = {  # linear RGB, from the house palette
    "wood": [0.258, 0.078, 0.038, 1.0],     # Brown
    "plaster": [0.768, 0.610, 0.445, 1.0],  # Plaster
    "metal": [0.45, 0.47, 0.50, 1.0],       # a cool steel grey
    "fabric": [0.55, 0.12, 0.10, 1.0],      # a red upholstery
}


def cube():
    """A unit cube on the ground, flat faces, UV 0..1 on each face."""
    faces = [  # normal, u axis, v axis
        ((1, 0, 0), (0, 0, -1), (0, -1, 0)), ((-1, 0, 0), (0, 0, 1), (0, -1, 0)),
        ((0, 1, 0), (1, 0, 0), (0, 0, 1)), ((0, -1, 0), (1, 0, 0), (0, 0, -1)),
        ((0, 0, 1), (1, 0, 0), (0, -1, 0)), ((0, 0, -1), (-1, 0, 0), (0, -1, 0)),
    ]
    pos, nrm, uv, idx = [], [], [], []
    for n, u, v in faces:
        n, u, v = map(np.array, (n, u, v))
        base = len(pos)
        for su, sv in ((0, 0), (1, 0), (1, 1), (0, 1)):
            p = n * 0.5 + u * (su - 0.5) + v * (sv - 0.5) + np.array([0, 0.5, 0])
            pos.append(p)
            nrm.append(n)
            uv.append((su, sv))
        a, b, c, d = base, base + 1, base + 2, base + 3
        # Counter-clockwise seen from outside (glTF front faces).
        tri = [a, b, c, a, c, d] if np.dot(np.cross(u, v), n) > 0 else [a, c, b, a, d, c]
        idx += tri
    return (np.array(pos, np.float32), np.array(nrm, np.float32),
            np.array(uv, np.float32), np.array(idx, np.uint16))


def swatches():
    doc = {"asset": {"version": "2.0", "generator": "tools/gen_texture_test.py"},
           "scene": 0, "scenes": [{"nodes": []}], "nodes": [], "meshes": [],
           "materials": [], "accessors": [], "bufferViews": []}
    binary = bytearray()
    tex = add_texture_refs(doc, binary, ["linear", "nearest"])
    pos, nrm, uv, idx = cube()
    attrs = {"POSITION": add_accessor(doc, binary, pos, "VEC3", 34962),
             "NORMAL": add_accessor(doc, binary, nrm, "VEC3", 34962),
             "TEXCOORD_0": add_accessor(doc, binary, uv, "VEC2", 34962)}
    indices = add_accessor(doc, binary, idx, "SCALAR", 34963)
    for row, f in enumerate(["linear", "nearest"]):
        for col, name in enumerate(TEXTURES):
            doc["materials"].append({
                "name": f"{name} ({'smooth' if f == 'linear' else 'crisp'})",
                "pbrMetallicRoughness": {"baseColorFactor": SWATCH_COLOURS[name],
                                         "baseColorTexture": {"index": tex[(name, f)]},
                                         "metallicFactor": 0, "roughnessFactor": 1}})
            doc["meshes"].append({"name": doc["materials"][-1]["name"], "primitives": [
                {"attributes": attrs, "indices": indices, "material": len(doc["materials"]) - 1}]})
            doc["nodes"].append({"name": doc["materials"][-1]["name"], "mesh": len(doc["meshes"]) - 1,
                                 "translation": [col * 1.5 - 2.25, 0, -row * 1.5]})
            doc["scenes"][0]["nodes"].append(len(doc["nodes"]) - 1)
    write_glb(MESH_DIR / "Texture_Swatches.glb", doc, binary)


def main():
    TEX_DIR.mkdir(parents=True, exist_ok=True)
    for name, make in TEXTURES.items():
        Image.fromarray(make(), "RGB").save(TEX_DIR / f"{name}.png", optimize=True)
    textured_cafe()
    swatches()
    print("wrote", sorted(p.name for p in TEX_DIR.iterdir()), "Cafe_Textured.glb", "Texture_Swatches.glb")


if __name__ == "__main__":
    main()
