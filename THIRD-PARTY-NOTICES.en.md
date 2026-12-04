# Third-party notices

**Language:** [Español](./THIRD-PARTY-NOTICES.md) · English

Puntovivo bundles the following assets. Each remains under its own licence.

## Fonts

All three families are bundled into the web and desktop builds through the
Fontsource npm packages, which carry the full licence text.

| Family | Used for | Copyright | Licence |
| --- | --- | --- | --- |
| Instrument Sans | Interface text | Copyright 2022 The Instrument Sans Project Authors (https://github.com/Instrument/instrument-sans) | SIL Open Font License 1.1 |
| Bricolage Grotesque | Titles and money figures | Copyright 2022 The Bricolage Grotesque Project Authors (https://github.com/ateliertriay/bricolage) | SIL Open Font License 1.1 |
| DM Mono | Codes and key caps | Copyright 2020 The DM Mono Project Authors (https://www.github.com/googlefonts/dm-mono) | SIL Open Font License 1.1 |

The SIL Open Font License 1.1 is available at https://openfontlicense.org.
The fonts are used unmodified and are not sold on their own.

The website serves its own fonts from `website/src/assets/fonts/`, with the full
licence text in `website/public/fonts/OFL-LICENSES.txt`, published with the site
at `/fonts/OFL-LICENSES.txt`.

| Family | Used for | Copyright | Licence |
| --- | --- | --- | --- |
| Inter | Website text | Copyright 2016 The Inter Project Authors (https://github.com/rsms/inter) | SIL Open Font License 1.1 |
| Source Serif 4 | Website headings | © 2014 - 2021 Adobe Systems Incorporated (http://www.adobe.com/), with Reserved Font Name ‘Source’ | SIL Open Font License 1.1 |
| JetBrains Mono | Website code | Copyright 2020 The JetBrains Mono Project Authors (https://github.com/JetBrains/JetBrainsMono) | SIL Open Font License 1.1 |

## Libraries

Bundled into the web build and loaded only on phones whose browser has no
built-in detector for retail barcodes.

| Library | Used for | Copyright | Licence |
| --- | --- | --- | --- |
| @zxing/library (https://github.com/zxing-js/library) | Reading barcodes with the phone camera | Copyright ZXing authors, ported to TypeScript by the ZXing-JS contributors | Apache License 2.0 |
| ts-custom-error (https://github.com/adriengibrat/ts-custom-error) | Error classes inside @zxing/library | Copyright (c) 2019 Adrien Gibrat | MIT License |

The Apache License 2.0 is available at https://www.apache.org/licenses/LICENSE-2.0.
Both packages are used unmodified; their npm packages carry the full licence text.

## Earlier contributions under the MIT License

Contributions merged before the move to AGPL-3.0-only, including those by
Andresdotdev, were received under the MIT License. As that license requires,
its notice stays with them:

```text
MIT License

Copyright (c) 2026 Johnny IV Young Ospino

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
