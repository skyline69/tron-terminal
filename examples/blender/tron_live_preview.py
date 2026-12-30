"""
Preview a Blender `.blend` scene interactively inside Tron via the Graphics 3D (G3) protocol.

Usage (headless preview right inside a Tron terminal):
    blender -b path/to/scene.blend --python examples/blender/tron_live_preview.py

Pass `-- --inline` to stream compressed `.glb` bytes over SSH instead of using a local file path.
Drag inside the viewport in Tron to orbit, Alt+drag or middle-drag to pan, scroll/Ctrl+scroll to zoom,
double-click to reset, and press `w`/`n`/`m`/`p`/`u` while focused to switch shading modes.
"""

import base64
import os
import sys
import tempfile
import zlib

import bpy

CHUNK_B64 = 4096


def emit_g3_file(path: str, asset_id: int = 1, cols: int = 56, rows: int = 24) -> None:
    b64 = base64.b64encode(path.encode("utf-8")).decode("ascii")
    sys.stdout.write(f"\x1b_G3a=T,i={asset_id},f=glb,t=f,c={cols},r={rows},s=pbr,bg=transparent,q=1;{b64}\x1b\\\n")
    sys.stdout.flush()


def emit_g3_inline(glb_bytes: bytes, asset_id: int = 1, cols: int = 56, rows: int = 24) -> None:
    compressed = zlib.compress(glb_bytes, level=6)
    b64 = base64.b64encode(compressed).decode("ascii")
    header = f"a=T,i={asset_id},f=glb,t=d,o=z,c={cols},r={rows},s=pbr,bg=transparent,q=1"
    if len(b64) <= CHUNK_B64:
        sys.stdout.write(f"\x1b_G3{header};{b64}\x1b\\\n")
        sys.stdout.flush()
        return

    offset = 0
    first = True
    while offset < len(b64):
        end = min(offset + CHUNK_B64, len(b64))
        more = 1 if end < len(b64) else 0
        chunk = b64[offset:end]
        if first:
            sys.stdout.write(f"\x1b_G3{header},m={more};{chunk}\x1b\\")
            first = False
        else:
            sys.stdout.write(f"\x1b_G3m={more},q=1;{chunk}\x1b\\")
        offset = end
    sys.stdout.write("\n")
    sys.stdout.flush()


def main() -> None:
    extra_args = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    use_inline = "--inline" in extra_args

    out_path = os.path.join(tempfile.gettempdir(), f"tron-3d-blender-{os.getpid()}.glb")
    bpy.ops.export_scene.gltf(filepath=out_path, export_format="GLB", export_apply=True)

    if use_inline:
        with open(out_path, "rb") as f:
            data = f.read()
        os.unlink(out_path)
        emit_g3_inline(data)
    else:
        emit_g3_file(out_path)


if __name__ == "__main__":
    main()
