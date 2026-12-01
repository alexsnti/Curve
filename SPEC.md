# negfix — Spec de développement

Convertisseur de négatifs photographiques scannés, en Rust.

## 1. Objectif

Application (lib + CLI) qui transforme un scan de négatif couleur ou N&B en image positive, avec une chaîne de traitement film-aware :

- linéarisation du scan (gamma du scanner),
- détection/échantillonnage de la bordure du film,
- passage en domaine densité, inversion par canal,
- balance des blancs pondérée,
- profils film + courbes tonales,
- export TIFF 16 bits avec métadonnées.

**Non-goels (v1)** : pas de GUI, pas de décodage RAW/DNG (seulement TIFF/JPEG « plats » scannés), pas d'intégration Lightroom, pas de profils ICC custom sur l'export (sRGB/ProPhoto via lcms2 suffisent).

## 2. Architecture

Workspace Cargo :

```
negfix/
├── crates/
│   ├── negfix-core/      # pipeline image, zéro IO fichiers (f32 in→f32 out)
│   ├── negfix-profiles/  # données: profils film, courbes, LUTs (serde + embedding)
│   ├── negfix-io/        # lecture/écriture TIFF/JPEG, exif
│   └── negfix-cli/       # clap, orchestration, parallélisme, progress
└── assets/
    └── profiles/*.json   # Portra400.json, TriX400.json, CineStill800.json, ...
```

Dépendances :

| Crate | Rôle |
|---|---|
| `image` | décodage TIFF/JPEG/PNG (16 bits requis pour TIFF) |
| `ndarray` | buffers image f32 (3×H×W) |
| `rayon` | parallélisation par lignes/de blocs |
| `clap` | CLI |
| `serde`/`serde_json` | profils film et configs |
| `kamadak-exif` | lecture des métadonnées scan |
| `lcms2` ou `rai-color` | conversions d'espaces (ProPhoto→sRGB à l'export) |

Contrainte transversale : tout le pipeline travaille en **f32 [0..1] linéaire**, 3 canaux RGBA→RGB, précision conservée jusqu'à l'export (TIFF 16 bits).

## 3. Modèles de données (negfix-core)

```rust
pub struct Image3 { pub w: u32, pub h: u32, pub data: Array3<f32> } // [3][h][w]

pub struct ScannerConfig { gamma_in: f32, gamma_out: f32 } // presets par scanner

pub struct FilmAnalysis {
    d_min: [f32; 3],       // densité film-base + voile (échantillon bordure/zone claire)
    d_max: [f32; 3],       // densité max (échantillon zone dense)
    wb_gains: [f32; 3],    // gains canaux issus du modèle WB choisi
    border_mask: Option<Mask>, // masque de bordure de film détectée
}

pub struct FilmProfile {
    id: String,
    color_model: ColorModel,             // ColorNegative | BW | Slide
    channel_curves: [[(f32, f32); N];3], // points de contrôle (inverted-density → output)
    tone_curve: Vec<(f32, f32)>,         // profil tonal (linéaire, log/cinéma, hard/soft)
    hsl_lut: Option<HslLut>,             // grading fin (hue/sat/lum), optionnel
}
```

## 4. Pipeline (étapes, contrats d'entrée/sortie)

Chaque étape = trait `Stage { fn run(&self, Image3) -> Image3 }`, testable isolément, séquencées dans un `Pipeline` configurable.

### 4.1 Linéarisation
`V_lin = (V_enc / MAX)^(γ_in)` avec `γ_in` du preset scanner (Flextight 1.8, Epson 1.8, générique 1.0/2.2). Entrée encodée (8/16 bits) → sortie linéaire f32.

### 4.2 Détection de bordure de film
- Gradient (Sobel 3×3) sur luminance → zone périphérique proche du cadre.
- Masque morphologique (dilate/erode) → zone « bordure » vs « image ».
- Option utilisateur : crop manuel ou buffer (`border_buffer` px).
- Sortie : `Mask` + zone utilisable pour échantillonnage.

### 4.3 Analyse (densités + WB)
Sur les pixels du masque de bordure (film-base) et un percentile bas (zone dense) :

```
D_c = -log10(max(L_c, ε) / L_white_ref)
d_min_c = percentile_10(D_c | bordure)
d_max_c = percentile_98(D_c | image, canaux individuels)
```

Modèles de WB (comme les méthodes observées dans les outils pro du domaine) :
- `linearFixed` : gains = moyennes bordure, fixe par pellicule
- `linearDynamic` : gains recalculés par image
- `mitteltonWeighted` / `shadowWeighted` / `highlightWeighted` : pondération gaussienne centrée sur la zone choisie

### 4.4 Inversion par densité
Par canal c :

```
X_c    = (D_c - d_min_c) / (d_max_c - d_min_c)   // 0..1, 0 = pas d'opacité
V'_c   = 1 - X_c                                  // inversion
V''_c  = clamp(V'_c * wb_gains_c, 0, 1)
```

### 4.5 Courbes canal + profil film
Évaluation spline cubique monotone sur les points de contrôle du `FilmProfile` (interpollée en LUT 4096 entrées, évaluation par lookup + interpolation linéaire). Courbes par canal puis courbe tonale globale.

### 4.6 Grading HSL (optionnel)
Conversion RGB→HSL, lookup trilinéaire sur `HslLut` (h×s×l), retour RGB. Uniquement si le profil en a une.

### 4.7 Encodage de sortie
- conversion ProPhoto (linéaire) → espace choisi (sRGB gamma 2.2, ou 16-bit linear tagged ProPhoto) via lcms2 ;
- TIFF 16 bits, compression deflate ;
- copie/extension des métadonnées (exif make/model/iso/focale scanner) via kamadak-exif.

## 5. Profils film (negfix-profiles)

Format JSON :

```json
{
  "id": "portra-400",
  "color_model": "color-negative",
  "gamma_in_default": 1.0,
  "channel_curves": { "r": [[0,0],[0.12,0.06],[0.5,0.55],[1,1]], ... },
  "tone_curve": [[0,0],[0.25,0.22],[0.75,0.82],[1,1]],
  "hsl_lut": { "dims": [36,16,16], "data": "base64:f32le" }
}
```

V1 : 3 profils génériques (`color-negative-generic`, `bw-generic`, `slide-generic`) + 2 profils marques à calibrer. Les courbes de départ sont dérivées des réponses dye-typiques publiques, à valider contre des scans de cibles (test golden).

## 6. CLI

```
negfix convert <input...> -o <dir> [--profile portra-400] [--tone cinematic]
              [--scanner flextight] [--wb midtoneWeighted]
              [--crop auto|manual] [--16bit] [--format tiff|jpeg]
negfix analyze <input>                      # dump analysis JSON (d_min/d_max/wb)
negfix presets list|show <id>
negfix profile-fit <target.tif> <source.tif>  # (v2) calibrage de profil depuis une paire
```

Parallélisme : `rayon` sur les images et sur les étapes par lot. Annulable (ctrl-c propre), barre de progression (`indicatif`).

## 7. Tests

1. **Unitaires par stage** : linéarisation (rond-trip gamma), densité (valeurs nominales), spline (monotonie sur 4096 pts, continuité), WB (cas synthétiques bornés).
2. **Rond-trip synthétique** : prendre une scène positive connue → simuler un négatif avec un modèle de teintures paramétrique (densité = f(couleur) connu) → le convertir → comparer (PSNR cible > 40 dB sur sRGB 8 bits).
3. **Golden images** : scans réels de cibles (X-Rite ColorChecker photographié sur négatif) convertis avec paramètres fixes → hash/PSNR vs bénédiction manuelle des courbes.
4. **Propriétés** : monotonie des courbes (pas d'inversion locale), bornage [0,1] partout, pas de NaN (fuzzing f32).

## 8. Jalons

| Jalon | Livrable |
|---|---|
| M0 | squelette workspace, `Image3`, IO TIFF 16 bits in/out, linéarisation |
| M1 | densités + inversion + WB linearFixed sur négatif couleur → TIFF positif « brut mais correct » |
| M2 | détection de bordure, crop auto, 3 modèles WB, mode N&B et diapositive |
| M3 | spline/LUT + `FilmProfile` JSON + 3 profils de départ, profils tonals |
| M4 | grading HSL, parallélisation finale, CLI complète, tests golden |
| M5 | polish : exif out, docs, release binaire (win/mac/linux) |
| (v2) | profil-fit auto, DNG, GUI/Tauri |

## 9. Risques / points de vigilance

- **16 bits obligatoire en entrée** : un scan JPEG 8 bits casse la précision des zones denses (d_max) — le mode JPEG ne doit jamais faire d'analyse sérieuse (warn CLI).
- **Robustesse d_min** : la bordure du film n'est pas toujours disponible (crop serré, scan full-frame) → fallback percentile image + mode manuel.
- **Stabilité des splines** : forcer la monotonie (algorithme de Fritsch-Carlson) sinon artefacts banding.
- **Espaces colorimétriques** : tout le calcul en linéaire, conversion gamma **uniquement à l'export** ; écrire l'ICC tag dans le TIFF pour éviter les surprises.
- **Résultats comparatifs** : la référence qualité, ce sont les conversions NLP/VueScan sur les mêmes scans ; prévoir un harness de comparaison côte à côte dès M2.
