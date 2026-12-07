# Minimal Portable Blank E3D Project

`PortableBlank.zip` contains a minimal empty AVEVA Everything3D (`APS` project code, folder `PortableBlank`) project archive (`408,023` bytes, `0.389 MB`) built for project-agnostic portable increment testing.

- Team: `AIOSPT`
- Writable Design DB: `AIOSPT/PTDESI1` (`DBNO 101`, `aps000/aps0101_0001`, `20,480` bytes)
- MDB: `/ALL`
- Catalogue / UDA: none (zero catalogue specs, zero UDAs)
- Env file: `evarsPortableBlank.bat` (uses `%~dp0` relative paths; zero machine-specific paths)

## Unpack and Verify

```powershell
pwsh -NoProfile -NonInteractive -File scripts/e3d/increment_suite/tools/New-PortableBlankProject.ps1 -UnpackTo output/live-portable-smoke/blank-unpacked
```

`New-PortableBlankProject.ps1` verifies `PortableBlank.zip` against `SHA256SUMS` before extracting and refuses to overwrite an existing `PortableBlank` directory unless `-Force` is passed.
