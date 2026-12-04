# Plan d'implémentation — modèle de tirage (mode « Print »)

Date : 2026-12-04. Statut : étapes 1 à 6 implémentées (voir `SPEC.md` §11).
Reste : validation sur une vraie mire photographiée sur film.

## Objectif

Ajouter à Curve un troisième mode de rendu, à côté de `Linear` (courbes) et
`Density` (retour à la scène) : **simuler un tirage couleur**. Le négatif reste
en densité et sert de filtre ; un papier paramétrique (filtrage, courbe par
couche, matrice de colorants) produit l'image.

Hors périmètre de ce plan : les données spectrales des fiches techniques
(prévues comme extension, §8). Les paramètres papier viennent d'un preset par
défaut réglé à la main, puis de l'ajustement sur mire avec `curve calib`.

## 1. Le modèle

Pour chaque pixel, canal c ∈ {R, G, B} :

1. **Densité du négatif relative au support**
   `Dn_c = -log10(V_c) - d_min_c` (V linéarisé, `d_min` de `FilmAnalysis`).
   Optionnel : `Dn = U · Dn` avec U une matrice 3×3 de démasquage
   (identité par défaut) qui remplace `color_separation`.
2. **Exposition du papier (log10)**
   `logE_c = exposure + light_c - Dn_c`
   `light` = filtrage de l'agrandisseur en densité (cyan figé à 0 par défaut,
   jaune/magenta réglables, comme au labo).
3. **Courbe caractéristique de chaque couche** (quantité de colorant, en
   densité sur son canal principal)
   `a_c = d_max_c · S(grade · k_c · (logE_c - m_c))`
   S = sigmoïde asymétrique (pied `toe_c`, épaule `shoulder_c`), monotone.
4. **Mélange des colorants**
   `Dp = M · a + paper_dmin` ; M 3×3, diagonale = 1, hors-diagonale ≥ 0
   (absorptions parasites de chaque colorant).
5. **Sortie** : `out_c = 10^(-Dp_c) / 10^(-paper_dmin)` (blanc papier = 1.0),
   linéaire, puis `EncodeOutput` (γ 2.2) comme aujourd'hui.

Environ 20 paramètres par papier : 3 × (k, m, toe, shoulder, d_max) + 6
hors-diagonales + `paper_dmin`. Réglages utilisateur : `exposure`, `grade`,
`light[3]`.

**Filtrage automatique** : on résout `light` (3 inconnues, Newton ou
bissection par canal, 4-5 itérations) pour qu'une densité de référence du
négatif (médiane de la zone de tons moyens, réutilise `zone_wb` / quantiles
existants) donne un gris neutre à la densité de tirage cible 0,75 (≈ gris 18 %).

## 2. Fichiers touchés

| Fichier | Changement |
|---|---|
| `crates/curve-core/src/print.rs` (nouveau) | `PaperModel`, `PrintSettings`, `sigmoid`, `print_pixel`, `PrintStage`, `auto_lights`, `PAPERS` |
| `crates/curve-core/src/stages.rs` | `InversionMode::Print`, champs `print: PrintSettings` dans `ConvertOptions` |
| `crates/curve-core/src/pipeline.rs` | branche Print dans `negative_convert` : densités relatives, puis `PrintStage` ; pas de `separate_and_expose` |
| `crates/curve-core/src/calib.rs` | `fit_print` (Nelder-Mead existant, objectif ΔE00), échantillonnage des patchs en densité |
| `crates/curve-core/src/lib.rs` | réexports |
| `crates/curve-io/src/lib.rs` | lecture/écriture JSON d'un `PaperModel` (garder `curve-core` sans dépendance) |
| `crates/curve-cli/src/main.rs` | `--render print`, `--paper`, `--lights`, `--print-exposure`, `--grade` ; `calib --model print` |
| `crates/curve-gui/src/main.rs` + `i18n.rs` | mode « Tirage », section de réglages, filtrage auto, application à la pellicule |
| `SPEC.md` | section 11 « Modèle de tirage » |

## 3. Étapes

Chaque étape = un commit qui compile, tests verts.

### Étape 1 — Cœur du modèle (`print.rs`)
- Types `PaperModel` / `PrintSettings`, `Default` = papier « Curve RA-4
  neutre » réglé à la main (contraste global ≈ 1,6-1,8 avec un négatif γ 0,6).
- `print_pixel([f32;3]) -> [f32;3]` pur, puis `PrintStage` parallèle (rayon).
  Perf : LUT 1D par couche indexée sur `logE` (4096 entrées), matrice,
  LUT pour `10^-x`.
- `auto_lights(densités de référence) -> [f32;3]`.
- **Tests** : sigmoïde monotone et bornée ; un négatif plus dense donne un
  tirage plus clair ; coin de gris d'un négatif synthétique (helper
  `physical_negative` existant) → gris neutre après `auto_lights` (chroma
  < 1 %) ; M = identité et sigmoïde en régime linéaire ≈ mode `Density`.

### Étape 2 — Intégration au pipeline et au CLI
- `InversionMode::Print` ; dans ce mode, `ToneCurveApply` et `AutoTone` sont
  sautés (le papier porte le ton), `HueLookStage` et `RetouchApply` restent.
- Négatifs couleur uniquement ; N&B et diapo inchangés (N&B Print = plus tard,
  une seule couche).
- CLI : options ci-dessus, `--paper` accepte un id intégré ou un fichier JSON.
- **Tests** : modes `Linear`/`Density` bit à bit identiques à avant ;
  `examples/diag_convert.rs` et `preview.rs` acceptent le mode Print.

### Étape 3 — Calibration sur mire
- `calib::fit_print(densités_24, refs_lab, init) -> PaperFit` :
  Nelder-Mead sur les ~20 paramètres + `exposure` et `light`, objectif =
  ΔE00 moyen + pénalités (monotonie, hors-diagonales dans [0 ; 0,5]).
- Échantillonnage au point d'entrée du modèle (densités relatives au support),
  comme `fit_profile` échantillonne au point d'application des LUT.
- CLI : `curve calib --negative-scan --fit --model print --out papier.json`.
- **Tests** : retrouver un papier volontairement déformé à ΔE00 moyen < 1,5
  (même principe que le test actuel de `fit_profile`) ; comparer sur une vraie
  mire le ΔE00 du mode Print à celui du profil actuel.

### Étape 4 — Interface
- Combo de rendu : « Courbe de ton » / « Densité » / **« Tirage »**.
- Section « Tirage » (visible en mode Tirage) : papier, exposition, grade,
  filtrage Y et M (C dans « avancé »), bouton « Filtrage auto ».
- Masquer profil de film, style de tirage et auto-ton en mode Tirage.
- `Settings`, sauvegarde/chargement (`save_current`, `load_doc_into_view`),
  presets utilisateur : ajouter les champs print.
- Chaînes FR/EN dans `i18n.rs`.

### Étape 5 — Étalonnage par pellicule
- « Appliquer le filtrage à la pellicule » : copie `light` + `exposure` vers
  les autres images (sous-ensemble de `sync_settings`), puis correction image
  par image.
- Option : filtrage auto calculé sur les statistiques cumulées de toutes les
  images ouvertes (médiane des densités de référence).

### Étape 6 — Documentation
- `SPEC.md` §11 : équations, paramètres, procédure de calibration.
- README : mode Tirage, commande `calib --model print`.

## 4. Points d'attention

- **Référence de densité** : tout est relatif à `d_min` (support). Si la
  bordure n'est pas détectée, l'estimation par quantile peut décaler
  l'exposition : l'afficher dans `LAST_ANALYSIS`.
- **Hautes lumières** : le papier sature naturellement (épaule) ; vérifier
  qu'aucun clip dur n'apparaît avant `EncodeOutput`.
- **Couleurs très saturées** : limite connue de la matrice 3×3 sans données
  spectrales.
- **Performance** : viser le même ordre de temps que le mode actuel sur un
  scan 24 Mpx (à mesurer avec `bench_*`).

## 5. Décisions à prendre

1. Cyan figé à 0 par défaut (usage labo) ou trois filtres libres ?
2. Le mode Tirage devient-il le mode par défaut une fois calibré ?
3. ~~JSON des papiers~~ — tranché : mini-parseur maison dans `curve-core::print`
   (`PaperModel::to_json` / `from_json`, bornes physiques vérifiées), pas de
   dépendance. `--paper` accepte un id intégré ou un fichier (papier seul ou
   rapport `calib --out`) ; `calib --model print --fit --paper-out` l'écrit.

## 6. Validation globale

- `cargo test --workspace` vert à chaque étape.
- Mesure ΔE00 sur au moins une mire photographiée sur film : Print vs profil
  actuel.
- Comparaison visuelle sur une pellicule complète (cohérence du filtrage).

## 7. Ordre de grandeur

Étapes 1-3 : le cœur, quelques centaines de lignes + tests. Étape 4 : la plus
longue côté code (GUI de 4 500 lignes). Étapes 5-6 : courtes.

## 8. Extension prévue (hors plan)

Données spectrales (fiches Kodak/Fuji ou mesures au spectrophotomètre) :
elles calculent M, les sensibilités et les courbes au lieu de les ajuster.
L'architecture ne change pas : seul le remplissage de `PaperModel` change.
