"""Test the Apple Silicon package preparation step without macOS tooling."""

import struct
import unittest
import uuid

from scripts.macos_uuid import with_content_uuid


def image(commands: bytes, count: int = 1) -> bytes:
    header = struct.pack("<8I", 0xFEEDFACF, 0x0100000C, 0, 2, count, len(commands), 0, 0)
    return header + commands + b"same payload"


def uuid_command(value: int) -> bytes:
    return struct.pack("<II", 0x1B, 24) + bytes([value]) * 16


class MacOSUUIDTests(unittest.TestCase):
    def test_only_the_uuid_changes(self) -> None:
        original = image(uuid_command(1))
        stamped = with_content_uuid(original)
        self.assertEqual(stamped, with_content_uuid(image(uuid_command(2))))
        self.assertEqual(stamped, with_content_uuid(stamped))
        self.assertEqual(stamped[:40], original[:40])
        self.assertEqual(stamped[56:], original[56:])
        self.assertEqual(uuid.UUID(bytes=stamped[40:56]).version, 8)
        self.assertNotEqual(stamped[40:56], with_content_uuid(original + b"!")[40:56])

    def test_invalid_signed_or_ambiguous_images_fail(self) -> None:
        command = uuid_command(1)
        for data in (
            b"", b"ELF!" + image(command)[4:], image(b"", 0), image(command, 0),
            image(command, 2), image(command * 2, 2),
            image(command + struct.pack("<4I", 0x1D, 16, 256, 32), 2),
            image(struct.pack("<II", 0x1B, 8)), image(struct.pack("<II", 0x1B, 24)),
        ):
            with self.subTest(size=len(data)), self.assertRaises(ValueError):
                with_content_uuid(data)
