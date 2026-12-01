# Curve — convertisseur gratuit de négatifs argentiques

Français · [English](README.md)

**Curve transforme les scans de vos négatifs en photos positives, prêtes à être partagées ou retouchées.**
C'est une application gratuite pour Windows et macOS : pas d'abonnement, pas de compte, tout se passe sur votre ordinateur.

Elle fonctionne avec les négatifs couleur, les négatifs noir et blanc et les diapositives,
scannés avec un appareil photo (RAW, TIFF, JPEG) ou un scanner de films.

[**Télécharger la dernière version**](https://github.com/alexsnti/Curve/releases/latest)

## Ce que Curve fait

- **Convertir un négatif** en positif, en couleur, en noir et blanc ou en diapositive, avec des profils de films et des styles de tirage
- **Recadrer** la zone utile, sans les bords de la pellicule : Curve peut proposer un cadre à l'ouverture
- **Retoucher** : lumière, couleur, courbes, détail, grain, vignettage, étalonnage, TSL, et presets Lightroom (`.xmp`, `.lrtemplate`)
- **Effacer les poussières** avec un pinceau : un clic par point, avec zoom
- **Exporter** en TIFF 16 bits (profil sRGB) ou en JPEG
- **Parle anglais, français et espagnol** : la langue se choisit en haut à droite

Curve lit les scans en TIFF et JPEG, ainsi que les fichiers bruts de la plupart des appareils photo (RAF, NEF, CR3, ARW, DNG…).

## Utiliser Curve

1. **Ouvrez** un scan : bouton Ouvrir, ou glissez le fichier dans la fenêtre.
2. Vérifiez le **recadrage** : Curve propose un cadre. Ajustez-le avec les poignées, puis **Appliquer**.
3. Réglez la **conversion** (type de film, couleur, lumière et contraste).
4. Pour retoucher, cliquez sur **Passer à la retouche** : l'image positive s'ouvre à l'étape Retoucher.
5. **Exportez** en TIFF ou en JPEG.

Raccourcis : **Ctrl+O** ouvrir, **Ctrl+E** exporter, **N** basculer entre converti et original,
**Entrée** valider un recadrage, **Échap** annuler.

## Installer

Téléchargez l'installateur sur la [page des versions](https://github.com/alexsnti/Curve/releases/latest) :

- **Windows** : lancez `Curve-Setup-*.exe` (ou décompressez la version portable). Windows peut signaler que l'application n'est pas signée : cliquez sur *Informations complémentaires*, puis *Exécuter quand même*.
- **macOS** : ouvrez `Curve-*.dmg` et glissez Curve dans Applications. Au premier lancement, faites un clic droit sur Curve, puis *Ouvrir*.

## Installer depuis les sources

Curve est écrit en Rust. Installez la [chaîne Rust](https://rustup.rs), puis, depuis le dossier du projet :

```powershell
cargo run --release -p curve-gui
```

La première compilation prend quelques minutes.

## Licence

À définir.
