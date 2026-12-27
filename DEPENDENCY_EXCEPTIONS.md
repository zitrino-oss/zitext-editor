# Dependency security exceptions

Owner: ZITEXT security maintainers  
Last checked against `Cargo.lock`: 2026-12-26 (`cargo audit` 0.23.0)  
Last accepted by the owners: 2026-10-07  
Next review: 2027-01-07

`cargo audit` reports no vulnerabilities apart from the three exceptions below,
which `src-tauri/.cargo/audit.toml` ignores. The application has no ignored
runtime advisory that is directly actionable in its own dependency
declarations.

## Ignored advisories

- `RUSTSEC-2026-0194` and `RUSTSEC-2026-0195`: `quick-xml 0.39.4` is used only by
  `wayland-scanner` at build time on first-party Wayland protocol XML. Runtime
  XML handling uses the patched dependency line (0.41.0). `wayland-scanner`
  can't take that version until upstream updates.
- `RUSTSEC-2026-0724`: `zbus 5.14.0` stops reading from D-Bus after a message
  with an unknown header field (local denial of service, medium severity). It is
  used only on Linux, through `tauri-plugin-single-instance` and
  `tauri-plugin-opener`. The latest versions of both (2.5.5 and 2.7.3) still
  require `zbus` 5, and the fix is in 6.9.0. ZITEXT uses it only to pass a second
  launch to the window that is already open. At worst, starting ZITEXT again
  (such as opening a file from the file manager) hangs or fails until that window
  is closed. Remove this exception once both plugins accept `zbus` 6.9.0 or later.

Two earlier exceptions are gone, because the affected versions are no longer in
`Cargo.lock`: `RUSTSEC-2026-0097` (`rand 0.7.3`) and `RUSTSEC-2024-0429`
(`glib 0.18.5`).

## Allowed warnings

`cargo audit` prints these without failing. They come through Tauri and its
plugins and cannot be replaced from ZITEXT's direct dependency list. They are
part of the same quarterly review.

| Crate | Warning | Comes in through |
|---|---|---|
| `pin-utils 0.1.0` | unmaintained (`RUSTSEC-2026-0441`) | `hyper` |
| `zbus_names 4.3.1`, `zvariant 5.10.0`, `zvariant_derive 5.10.0` | unmaintained, merged into `zbus` 6 (`RUSTSEC-2026-0370` to `0372`) | `zbus` 5 (Linux) |
| `rustix 1.1.4` | unsound (`RUSTSEC-2026-0486`), only in its extended-attribute functions; fixed in 1.1.6 | `tempfile`, `zbus` and others |
| `async-executor 1.14.0` | yanked | `zbus` (Linux) |
| `clipboard-win 5.4.1` | yanked | `arboard` (Windows) |
| `pin-project-lite 0.2.17` | yanked | `tokio`, `hyper` and others |

CI runs `cargo audit` on every change and once a week, so new advisories are
visible.
