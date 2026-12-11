<img src="/build-assets/relined-icon.svg" width=125>

# Relined
Relined is an extensible, performant fork of [Cipherline Desktop](https://github.com/cipherline-chat/cipherline-desktop). They look very similar but have a different backend and some custom features that power users may find cooler:

- User-created custom JavaScript/TypeScript plugins
- Native system WebViews (via Tauri), giving excellent startup times and package sizes
- Svelte instead of React for the frontend UI

| Metric                  | Relined            | Cipherline         |
|-------------------------|--------------------|--------------------|
| Startup time            | 0.37 s             | 0.87 s             |
| Bundle size (macOS)     | 39 MB (34 MB DMG)  | 823 MB (259 MB DMG)|
| Peak memory usage (1m)  | 926 MB             | 1,037 MB           |
| Avg memory usage (1m)   | 439 MB             | 582 MB             |

<sub>Collected on macOS 27.2.1 / 16GB of RAM / M4 (Apple Silicon) chip</sub>

## Downloads
We distribute downloads on the [Releases](https://github.com/bendaws/relined) page. You can pick up a copy for your system in the following formats:

| System            | Format(s)                |
|-------------------|--------------------------|
| Debian/Ubuntu     | .deb, .tar.gz            |
| RHEL/Fedora       | .rpm, .tar.gz            |
| macOS (M-series)  | .dmg                     |
| Windows 10/11     | .msi                     |