# Third-party notices

Janusly ships the following third-party assets inside the web bundle. Each
licence text sits beside its file.

## Fonts

| Family | Version | Licence | Source | File | Licence text |
|---|---|---|---|---|---|
| Inter Tight | Fontsource 5.3.0 | SIL Open Font License 1.1 | https://github.com/rsms/inter-tight via `@fontsource-variable/inter-tight` | `web/src/assets/fonts/inter-tight-latin-wght.woff2` | `web/src/assets/fonts/OFL.txt` |
| JetBrains Mono | 2.211 (Fontsource 5.3.0) | SIL Open Font License 1.1 | https://github.com/JetBrains/JetBrainsMono via `@fontsource-variable/jetbrains-mono` | `web/src/assets/fonts/jetbrains-mono-latin-wght.woff2` | `web/src/assets/fonts/OFL-jetbrains-mono.txt` |
| Fraunces | 1.000 (Fontsource 5.3.0) | SIL Open Font License 1.1 | https://github.com/undercasetype/Fraunces via `@fontsource-variable/fraunces` | `web/src/assets/fonts/fraunces-numerals-600.woff2` | `web/src/assets/fonts/OFL-fraunces.txt` |

The files are subsets made with fontTools: Latin only, no hinting. JetBrains
Mono keeps the 500–700 weight axis and kerning. Fraunces is a static 600 weight
instance at optical size 72 holding only digits, space, `.` `,` `:` `$` and `%`,
with every digit set to the widest digit's advance and no kerning, so counts do not
shift as they change.
