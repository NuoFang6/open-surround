# Changelog

All notable changes to open-surround. Versions follow [Semantic Versioning](https://semver.org/);
before 1.0, a minor version may add features or change behaviour.

## Unreleased

### Added
- **Windows: copies to other devices** (experimental), on the **Uscita** page of the settings
  window. The default output device, where Dolby Access does the processing, always plays; the
  ticked devices receive a copy of its sound, already processed. A background process,
  `os-mirror-serve`, does the copying: the window starts it and registers it to start at login
  while at least one device is ticked. It corrects the clock drift between devices, keeps the
  copy at full level whatever the volume of the default device, reconnects a device that is
  switched off and on again, and follows a change of the default device. The copy arrives a few
  tens of milliseconds late and includes system sounds; keep spatial audio off on the devices
  that receive it.
- `os-mirror` (Windows): `--trace` writes per-packet CSV files for diagnosis.
- **Prebuilt package for Windows**: `open-surround-<version>-windows-x86_64.zip`, attached to
  each release next to the Linux package, with the settings window, `os-mirror-serve` and
  `os-mirror`. No DLL needed: on Windows the Dolby processing stays in Dolby Access.
  `dist/windows/package.ps1` builds it locally. The window no longer opens a console window in
  release builds.

### Fixed
- `os-mirror` (Windows): the drift estimate now uses the arrival time of the loopback packets,
  whose own timestamps are about 20 ms late. Before, the drift between two devices was corrected
  in jumps every few minutes instead of continuously. (#33)

## 0.4.0 — 2026-11-29

### Added
- **Output devices** (the new **Uscita** page of the settings window, at the bottom of the
  profile list): choose which devices the processed sound plays on. Nothing ticked: PipeWire
  decides, as before. One device: the sound always goes there. Two or more: it plays on all of
  them together, with Dolby on each (for example wired headphones and Bluetooth earbuds);
  open-surround creates the combined output itself and removes it when you go back to one
  device. **Sincronia**, on by default, delays the faster devices to match the slowest. A
  device that is off stays ticked and joins again when it comes back. The choice is saved and
  restored at login. (#17, #18, #19)
- `os-ctl uscite` (devices, as one JSON line), `os-ctl uscita auto|<device>…`,
  `os-ctl sincronia on|off`; `os-ctl stato` now reports `uscita=auto|<number of devices>`.
  (#17, #18)

### Changed
- The settings file now ignores fields it does not know, so a file written by a later version
  stays readable. (#20)

### Notes
- With nothing ticked in **Uscita**, open-surround behaves exactly as 0.3.0, including the
  output device PipeWire remembers for it.
- With output devices ticked, the settings file can't be read by 0.3.0 or earlier. If you go
  back to 0.3.0 by hand, untick them first.

## 0.3.0 — 2026-11-16

### Added
- **Global on/off switch** ("Elaborazione Dolby", at the top of the settings window). Off, the
  outputs stay where they are but Dolby's module is not used: stereo apps play unchanged and
  5.1/7.1 games are folded down to plain stereo (centre, side, rear and height channels at −3 dB
  on their side, LFE dropped). Handy to compare with and without Dolby, or to listen to
  something without virtualization, without moving any app. The switch is saved; turning it back
  on restarts Dolby's processing from a clean state. (#12)
- `os-ctl dolby on|off`, `os-pipewire --bypass`; `os-ctl stato` now reports `dolby=on|off`. (#12)

### Fixed
- The settings window starts on Windows (it no longer needs `XDG_RUNTIME_DIR`), and the
  workspace tests build there. (#10)
- PE loader: the free-threaded marshaler's `QueryInterface` returns `E_POINTER` on a null output
  pointer instead of writing to it. (#6)

### Notes
- The settings file stays readable by 0.2.0 unless the switch is off. If you go back to 0.2.0
  by hand, turn Dolby processing on first.

## 0.2.0 — 2026-11-12

### Added
- Updates from the settings window: signed releases (minisign), check of the installed Dolby
  DLL, automatic rollback if the service does not come back. (#1)
- Version and commit in every binary (`os-ctl versione`). (#1)

## 0.1.0 — 2026-11-12

First public release: Dolby's original module in a PipeWire node (7.1 sink for games, stereo
sink for apps), the seven Dolby Access profiles with byte-identical profile data, the settings
window, the systemd user service and the prebuilt Linux package.
