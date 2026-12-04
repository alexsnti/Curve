# Curve : un convertisseur gratuit de négatifs argentiques

Français · [English](README.md)

Curve transforme les scans de négatifs en photos positives. C'est une application de bureau pour Windows et macOS, gratuite, sans compte ni abonnement, et vos fichiers restent sur votre ordinateur.

Elle gère les négatifs couleur, les négatifs noir et blanc et les diapositives, que vous les ayez passés au scanner ou photographiés avec un appareil numérique.

[**Télécharger la dernière version**](https://github.com/alexsnti/Curve/releases/latest)

## Comment ça marche

Le recadrage vient d'abord, et il compte plus qu'on ne croit : les bords de la pellicule faussent l'analyse. Curve propose donc un cadre à l'ouverture du scan, que vous ajustez avec les poignées.

Vous réglez ensuite la conversion : type de film, rendu du film, style de tirage, balance des blancs. Curve inverse le scan à partir de la densité du film plutôt que par une simple inversion, ce qui explique que les couleurs tiennent.

Pour les négatifs couleur, il existe aussi un mode **Tirage**, qui simule un tirage couleur en chambre noire. Le négatif filtre la lumière d'un papier qui a son propre contraste et ses propres colorants. Vous le réglez comme sous l'agrandisseur : exposition du papier, grade de contraste, filtres jaune et magenta. Le filtrage est automatique par défaut. **Tirer toute la pellicule pareil** donne un même filtrage à toutes les images ouvertes : un coucher de soleil garde ses couleurs chaudes au lieu d'être neutralisé.

Pour adapter le papier à votre film, photographiez une mire ColorChecker dessus et ajustez un papier avec l'outil en ligne de commande. Chargez ensuite le fichier du papier dans la section Tirage.

La commande `curve` est installée à côté de l'application : dans `C:\Program Files\Curve` sous Windows, dans `Curve.app/Contents/MacOS` sous macOS :

```powershell
curve calib mire.tif --corners "x,y;x,y;x,y;x,y" --negative-scan --model print --fit --paper-out papier.json
```

Quand le positif vous convient, vous passez à la retouche. Exposition, couleur, courbe des tons, détail, grain, vignettage, étalonnage et TSL y sont, et les presets Lightroom (`.xmp`, `.lrtemplate`) s'importent tels quels. Un pinceau correcteur retire les poussières : un clic par point, avec zoom. L'export se fait en TIFF 16 bits (sRGB) ou en JPEG.

L'interface existe en anglais, en français et en espagnol ; le menu de langue est en haut à droite.

## Formats

Curve ouvre les TIFF, les JPEG et les RAW (RAF, NEF, CR3, ARW, DNG et d'autres). Les RAF de Fuji sont les plus testés ; les autres marques passent par le même décodeur mais ont été moins éprouvées, donc signalez-le si l'une d'elles donne un mauvais rendu.

## Utilisation

1. **Ouvrez** un scan avec le bouton Ouvrir, ou glissez le fichier dans la fenêtre.
2. Vérifiez le **recadrage**. Ajustez le cadre proposé avec les poignées, puis **Appliquer**.
3. Réglez la **conversion**.
4. Cliquez sur **Passer à la retouche** pour ouvrir l'image positive et la retoucher.
5. **Exportez** en TIFF ou en JPEG.

Raccourcis : **Ctrl+O** ouvrir, **Ctrl+E** exporter, **N** basculer entre converti et original, **Entrée** valider un recadrage, **Échap** annuler.

## Installer

Téléchargez l'installateur sur la [page des versions](https://github.com/alexsnti/Curve/releases/latest).

- **Windows** : lancez `Curve-Setup-*.exe`, ou décompressez la version portable. L'application n'est pas encore signée, donc Windows vous avertira : cliquez sur *Informations complémentaires*, puis *Exécuter quand même*.
- **macOS** : ouvrez `Curve-*.dmg` et glissez Curve dans Applications. Au premier lancement, faites un clic droit sur Curve, puis *Ouvrir*.

## Compiler depuis les sources

Curve est écrit en Rust. Installez la [chaîne Rust](https://rustup.rs), puis lancez depuis le dossier du projet :

```powershell
cargo run --release -p curve-gui
```

La première compilation prend quelques minutes.

## Licence

Aucune pour l'instant.
