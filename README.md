# Curve

> Analog photography is expensive enough, treatment should be free.

Convertisseur de négatifs photographiques scannés (Rust). Spec complète : [`SPEC.md`](SPEC.md).

## État

M0→M4 livrés :

- conversion négatif couleur / **N&B** / **diapositive** (densités, inversion par canal, étirement)
- **détection de bordure de film** (masque clair périphérique → d_min exact par canal, fallback quantile)
- **balance des blancs** par zones : point blanc dynamique, mi-tones, ombres, hautes lumières pondérés
- **séparation des couleurs** dans le domaine densité (diaphonie des colorants)
- **profils film** + **courbes tonales** (splines monotones Fritsch-Carlson → LUT 4096) : generic,
  portra-400 (approx.), bw-fine ; tonalités linéaire / douce / cinéma (log) / profonde
- **parallélisation** rayon de toutes les étapes pixel
- export **TIFF avec profil ICC sRGB embarqué** (writer TIFF maison, tag 34675) ou JPEG 8 bits

## Usage GUI

```powershell
target\release\curve-gui.exe
```

Aperçu interactif (thumb 720 px) : ouverture de scan, bascule Négatif/Positif, réglages live
(scanner, gamma, séparation couleurs, modèle couleur, WB, bordure, profil film, tonalité, quantiles),
export plein format en thread de fond.

Entrées supportées : TIFF/JPEG via `image`, et RAW via `rawler` (moteur dnglab) —
RAF Fuji, NEF, CR2/CR3, ARW, ORF, RW2, DNG, 3FR… avec dématisation bilinéaire
Bayer/X-Trans, recadrage de la zone utile et normalisation black/white levels.
Les RAW (camera scan) sont linéaires : preset `generic` recommandé ; le WB du boîtier
n'est pas appliqué, la teinte est neutralisée par le WB du pipeline.

## Usage CLI

```powershell
target\release\curve.exe convert scan.tif -o positif.tif
target\release\curve.exe convert scan.RAF -o positif.tif --film portra-400 --tone cinematic
target\release\curve.exe convert scan.tif -o positif.tif --color bw --scanner flextight
target\release\curve.exe convert scan.tif -o positif.tif --wb midtone --color-separation 1.3 --no-border
```

## Tests

```powershell
cargo test --workspace
```

Les tests clés (curve-core) simulent un négatif **physique** (courbe H&D : une scène claire
donne un film dense, gammas de couches différents) :

- `roundtrip_physical_negative` : reconstruit la scène linéaire, erreur moyenne < 0.01 ;
- `inversion_is_increasing_and_neutral` : une scène plus claire sort plus claire, un gris reste gris ;
- `bw_inversion_is_increasing` : idem en N&B.

Diagnostics : `cargo run --release -p curve-cli --example physical_check` (rampe de gris par
mode d'inversion) et `--example diag_convert` (bout en bout avec bordure de film).

## Inversion (mode densité, défaut)

Le film est linéaire en log(exposition) : `D_c = d_min_c + γ_c·log10(H)`. Par canal,
`x = (D - d_min)/(d_max - d_min)` donne la log-exposition normalisée (ce qui égalise les γ des
couches), puis la lumière de la scène vaut `10^(R·(x-1))`, avec `R = (d_max - d_min)_vert / film_gamma`
(plage de la scène en log10, `film_gamma` = 0.6 par défaut). Les courbes film/tonalité
s'appliquent ensuite dans le domaine encodé (γ 2.2).

## Structure

| Crate | Rôle |
|---|---|
| `curve-core` | pipeline d'étapes, analyse de densités, inversion, WB — zéro IO |
| `curve-io` | chargement/sauvegarde RGB16 TIFF/JPEG |
| `curve-cli` | CLI `convert`, exemples |

## Prochaines étapes (spec §8)

- M2 : détection de bordure de film, crop auto, 3 modèles WB, modes N&B / diapositive
- M3 : splines monotones → LUT, profils film JSON, profils tonals
- M5 : ICC tag à l'export (lcms2), métadonnées EXIF
