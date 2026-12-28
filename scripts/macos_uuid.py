"""Assign a content-based UUID to an unsigned Norma arm64 build before signing."""

import hashlib
from pathlib import Path
import struct
import sys


def with_content_uuid(image: bytes) -> bytes:
    """Change only the existing LC_UUID of a thin, unsigned arm64 executable."""
    # mach_header_64, followed by sizeofcmds bytes of aligned load commands.
    if len(image) < 32:
        raise ValueError("truncated Mach-O header")
    magic, cpu, _, kind, count, size = struct.unpack_from("<6I", image)
    if (magic, cpu, kind) != (0xFEEDFACF, 0x0100000C, 2) or size > len(image) - 32:
        raise ValueError("expected a little-endian arm64 Mach-O executable")
    pos, end = 32, 32 + size
    slot = None
    for _ in range(count):
        if pos + 8 > end:
            raise ValueError("truncated Mach-O command")
        cmd, length = struct.unpack_from("<II", image, pos)
        if length < 8 or length % 8 or pos + length > end:
            raise ValueError("invalid Mach-O command size")
        if cmd == 0x1D:  # LC_CODE_SIGNATURE
            raise ValueError("expected an unsigned build")
        if cmd == 0x1B:  # LC_UUID
            if length != 24 or slot is not None:
                raise ValueError("invalid or duplicate LC_UUID")
            slot = pos + 8
        pos += length
    if pos != end or slot is None:
        raise ValueError("inconsistent Mach-O commands or missing LC_UUID")

    # Derive an RFC 9562 version 8 UUID from the final, stripped executable.
    # The linker's UUID can depend on inputs no longer present after stripping.
    result = bytearray(image)
    result[slot:slot + 16] = bytes(16)
    result[slot:slot + 16] = hashlib.sha256(result).digest()[:16]
    result[slot + 6] = (result[slot + 6] & 0x0F) | 0x80
    result[slot + 8] = (result[slot + 8] & 0x3F) | 0x80
    return bytes(result)


if __name__ == "__main__":
    source, output = map(Path, sys.argv[1:])
    stamped = with_content_uuid(source.read_bytes())
    with output.open("xb") as f:
        f.write(stamped)
    output.chmod(0o755)
