"""Compiles renium_film_shader.hlsl into renium_film_shader.h, on Windows."""
import ctypes
from pathlib import Path

here = Path(__file__).parent
source = (here / "renium_film_shader.hlsl").read_bytes()
compiler = ctypes.WinDLL("d3dcompiler_47")
OPTIMIZED = 1 << 15


def content(blob):
    table = ctypes.cast(ctypes.cast(blob, ctypes.POINTER(ctypes.c_void_p))[0], ctypes.POINTER(ctypes.c_void_p))
    start = ctypes.WINFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p)(table[3])(blob)
    size = ctypes.WINFUNCTYPE(ctypes.c_size_t, ctypes.c_void_p)(table[4])(blob)
    return ctypes.string_at(start, size)


def compiled(entry, name):
    code, said = ctypes.c_void_p(), ctypes.c_void_p()
    result = compiler.D3DCompile(source, ctypes.c_size_t(len(source)), None, None, None, entry, b"cs_5_0",
                                 OPTIMIZED, 0, ctypes.byref(code), ctypes.byref(said))
    if result:
        raise SystemExit(content(said).decode())
    bytes_ = content(code)
    rows = [", ".join(str(byte) for byte in bytes_[at:at + 24]) for at in range(0, len(bytes_), 24)]
    print(name, len(bytes_), "bytes")
    return f"static const unsigned char {name}[] = {{\n    " + ",\n    ".join(rows) + ",\n};\n"


text = "#pragma once\n// renium_film_shader.hlsl, compiled by film_shader.py.\n"
text += compiled(b"main", "kFilmShader") + compiled(b"keep", "kWholeShader")
(here / "renium_film_shader.h").write_text(text, newline="\n")
