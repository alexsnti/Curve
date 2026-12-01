# Curve

> Analog photography is expensive enough, treatment should be free.

Curve transforme les scans de vos négatifs en photos positives, prêtes à être
partagées ou retouchées. Il fonctionne sur votre ordinateur, sans abonnement
ni compte.

## Ce que Curve fait

- **Convertir un négatif** en positif, en couleur, en noir et blanc ou en diapositive
- **Recadrer** la zone utile, sans les bords de la pellicule : Curve peut proposer un cadre à l'ouverture
- **Choisir un rendu** : profils de films, courbes de tons, balance des blancs
- **Retoucher** : lumière, couleur, courbes, détail, grain, vignettage, et presets Lightroom (`.xmp`, `.lrtemplate`)
- **Effacer les poussières** avec un pinceau : un clic par point, avec zoom
- **Exporter** en TIFF 16 bits (profil sRGB) ou en JPEG

Curve lit les scans en TIFF et JPEG, ainsi que les fichiers bruts de la plupart
des appareils photo (RAF, NEF, CR3, ARW, DNG…).

## Utiliser Curve

1. Ouvrez un scan : bouton **Ouvrir**, ou glissez le fichier dans la fenêtre.
2. Vérifiez le **recadrage** : Curve propose un cadre. Ajustez-le avec les poignées, puis **Appliquer**.
3. Réglez la **conversion** dans l'onglet NÉGATIF.
4. Pour retoucher, cliquez sur **Générer le JPG** : l'image s'ouvre dans l'onglet RETOUCHE.
5. Exportez en TIFF ou en JPEG avec **Exporter**.

Raccourcis utiles : **Ctrl+O** ouvrir, **Ctrl+E** exporter, **N** basculer
entre positif et négatif, **Entrée** valider un recadrage, **Échap** annuler.

## Installer depuis les sources

Curve est écrit en Rust. Pour le compiler, installez la [chaîne Rust](https://rustup.rs),
puis, depuis le dossier du projet :

```powershell
cargo run --release -p curve-gui
```

La première compilation prend quelques minutes.

## Licence

À définir.
