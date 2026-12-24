// Fails when a Windows program needs a DLL that a clean Windows 10/11 x64 does not have.
// Such a program does not start: Windows shows "X.dll was not found" before any of our
// code runs. The Visual C++ runtime (VCRUNTIME140.dll, MSVCP140.dll) is the usual case.
// Same idea as ShellX Cut's scripts/lib/windows-pe-imports.mjs.
//
// Usage: node desktop/scripts/windows-pe-imports.mjs <program.exe>...
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

// Parts of Windows that the app imports. Add a name only after checking that a clean
// install of every supported Windows has it.
const WINDOWS_DLLS = new Set([
  "advapi32.dll",
  "api-ms-win-core-synch-l1-2-0.dll",
  "api-ms-win-core-winrt-l1-1-0.dll",
  "bcrypt.dll",
  "bcryptprimitives.dll",
  "comctl32.dll",
  "crypt32.dll",
  "dwmapi.dll",
  "gdi32.dll",
  "kernel32.dll",
  "ntdll.dll",
  "ole32.dll",
  "oleaut32.dll",
  "shell32.dll",
  "shlwapi.dll",
  "user32.dll",
  "ws2_32.dll",
]);
// The Universal C Runtime is part of Windows 10 and later.
const UNIVERSAL_CRT = /^api-ms-win-crt-[a-z0-9-]+-l1-1-0\.dll$/;

// Names in the import and delay-load import tables of a 64-bit PE file.
export function peImports(bytes) {
  const pe = bytes.length > 64 && bytes.toString("latin1", 0, 2) === "MZ" ? bytes.readUInt32LE(0x3c) : -1;
  const optional = pe + 24;
  if (pe < 0 || bytes.toString("latin1", pe, pe + 4) !== "PE\0\0" || bytes.readUInt16LE(optional) !== 0x20b) {
    throw new Error("not a 64-bit Windows program");
  }
  const sections = Array.from({ length: bytes.readUInt16LE(pe + 6) }, (_, index) => {
    const header = optional + bytes.readUInt16LE(pe + 20) + index * 40;
    const [virtualSize, address, rawSize, raw] = [8, 12, 16, 20].map((at) => bytes.readUInt32LE(header + at));
    return { address, raw, size: Math.max(virtualSize, rawSize) };
  });
  const offset = (rva) => {
    const section = sections.find((entry) => rva >= entry.address && rva < entry.address + entry.size);
    if (!section) throw new Error("import table points outside the program");
    return section.raw + rva - section.address;
  };
  const names = [];
  // Directory 1 is the import table (20-byte rows, name at 12); 13 is delay-load (32-byte rows, name at 4).
  for (const [directory, rowSize, nameAt] of [[1, 20, 12], [13, 32, 4]]) {
    const table = bytes.readUInt32LE(optional + 112 + directory * 8);
    if (!table) continue;
    for (let row = offset(table); bytes.readUInt32LE(row + nameAt) !== 0; row += rowSize) {
      const start = offset(bytes.readUInt32LE(row + nameAt));
      names.push(bytes.toString("latin1", start, bytes.indexOf(0, start)));
    }
  }
  return names;
}

export function missingOnCleanWindows(names) {
  return names.filter((name) => !WINDOWS_DLLS.has(name.toLowerCase()) && !UNIVERSAL_CRT.test(name.toLowerCase()));
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const files = process.argv.slice(2);
  if (!files.length) {
    console.error("usage: windows-pe-imports.mjs <program.exe>...");
    process.exit(2);
  }
  for (const file of files) {
    const names = peImports(readFileSync(file));
    const missing = missingOnCleanWindows(names);
    if (!names.length || missing.length) {
      console.error(`FAIL: ${file} needs DLLs that a clean Windows does not have: ${missing.join(", ") || "(no imports read)"}`);
      process.exitCode = 1;
    } else console.log(`OK: ${file} imports only DLLs that Windows has (${names.length})`);
  }
}
