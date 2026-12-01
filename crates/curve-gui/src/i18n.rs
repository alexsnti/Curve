//! Interface translations. English is the default; French and Spanish are selectable.
//!
//! The source strings in the code are the French texts: `t("Ouvrir…")` returns the
//! text in the current language. A text missing from the table is shown as written.
//! Texts with values use numbered placeholders: `tf("{0} en attente", &[n.to_string()])`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    Fr,
    Es,
}

impl Lang {
    pub const ALL: [Lang; 3] = [Lang::En, Lang::Fr, Lang::Es];

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Fr => "fr",
            Lang::Es => "es",
        }
    }

    /// Name of the language in that language.
    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Fr => "Français",
            Lang::Es => "Español",
        }
    }

    fn from_code(s: &str) -> Option<Lang> {
        match s.trim().to_lowercase().as_str() {
            "en" => Some(Lang::En),
            "fr" => Some(Lang::Fr),
            "es" => Some(Lang::Es),
            _ => None,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn lang() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::Fr,
        2 => Lang::Es,
        _ => Lang::En,
    }
}

pub fn set_lang(l: Lang) {
    CURRENT.store(
        match l {
            Lang::En => 0,
            Lang::Fr => 1,
            Lang::Es => 2,
        },
        Ordering::Relaxed,
    );
}

fn pref_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("curve").join("lang"))
}

/// Reads the saved language (English when none was chosen).
pub fn load_pref() {
    let saved = pref_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| Lang::from_code(&s));
    set_lang(saved.unwrap_or(Lang::En));
}

pub fn save_pref() {
    if let Some(p) = pref_path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, lang().code());
    }
}

fn table() -> &'static HashMap<&'static str, (&'static str, &'static str)> {
    static T: OnceLock<HashMap<&'static str, (&'static str, &'static str)>> = OnceLock::new();
    T.get_or_init(|| TABLE.iter().map(|&(fr, en, es)| (fr, (en, es))).collect())
}

/// Text in the current language.
pub fn t<'a>(fr: &'a str) -> &'a str {
    match lang() {
        Lang::Fr => fr,
        l => match table().get(fr) {
            Some(&(en, es)) => {
                if l == Lang::En {
                    en
                } else {
                    es
                }
            }
            None => fr,
        },
    }
}

/// Text with `{0}`, `{1}`… replaced by `args`.
pub fn tf(fr: &str, args: &[String]) -> String {
    let mut s = t(fr).to_string();
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), a);
    }
    s
}

/// (French, English, Spanish)
const TABLE: &[(&str, &str, &str)] = &[
    // --- identiques dans les trois langues
    ("Curve", "Curve", "Curve"),
    ("Presets…", "Presets…", "Presets…"),
    ("Presets", "Presets", "Presets"),
    ("SYNC", "SYNC", "SYNC"),
    ("ORIGINAL", "ORIGINAL", "ORIGINAL"),
    ("›", "›", "›"),
    ("+", "+", "+"),
    ("-", "-", "-"),
    ("↺", "↺", "↺"),
    ("↻", "↻", "↻"),
    ("↔", "↔", "↔"),
    ("profil d'objectif", "lens profile", "perfil de objetivo"),
    ("aberrations chromatiques", "chromatic aberration", "aberración cromática"),
    // --- états et messages
    ("Aucun fichier ouvert.", "No file open.", "Ningún archivo abierto."),
    ("Recadrage suggéré appliqué. Modifiable avec Recadrer.", "Suggested crop applied. You can still change it with Crop.", "Recorte sugerido aplicado. Aún puedes cambiarlo con Recortar."),
    ("Tous les fichiers", "All files", "Todos los archivos"),
    ("Chargement…", "Loading…", "Cargando…"),
    ("Préparation de l'image à retoucher…", "Preparing the image for retouching…", "Preparando la imagen para retocar…"),
    ("Export plein format en cours…", "Exporting at full size…", "Exportando a tamaño completo…"),
    ("Analyse pleine résolution en cours…", "Full-resolution analysis running…", "Análisis a resolución completa en curso…"),
    ("Réglages copiés.", "Settings copied.", "Ajustes copiados."),
    ("Réglages collés.", "Settings pasted.", "Ajustes pegados."),
    ("Réglages synchronisés sur {0} autre(s) image(s).", "Settings synced to {0} other image(s).", "Ajustes sincronizados en {0} imagen(es) más."),
    ("Chargement ({0}s) : {1}", "Loading ({0}s): {1}", "Carga ({0}s): {1}"),
    ("Crash du décodeur ({0}s) : erreur inconnue", "Decoder crashed ({0}s): unknown error", "Fallo del decodificador ({0}s): error desconocido"),
    ("crash pendant la génération", "crashed while preparing the image", "fallo al preparar la imagen"),
    ("crash pendant l'export", "crashed during export", "fallo durante la exportación"),
    ("Préparation de l'image : {0}", "Preparing the image: {0}", "Preparación de la imagen: {0}"),
    ("Export terminé : {0}", "Export done: {0}", "Exportación terminada: {0}"),
    ("Export : {0}", "Export: {0}", "Exportación: {0}"),
    ("Analyse {0}×{1} — dmin=[{2}] dmax=[{3}]", "Analysis {0}×{1} — dmin=[{2}] dmax=[{3}]", "Análisis {0}×{1} — dmin=[{2}] dmax=[{3}]"),
    ("Analyse : crash ({0}s)", "Analysis: crash ({0}s)", "Análisis: fallo ({0}s)"),
    ("Chargé en {0}s : {1} · Conseil : recadrez d'abord (Recadrer) pour retirer les bords de la pellicule.", "Loaded in {0}s: {1} · Tip: crop first (Crop) to remove the film borders.", "Cargado en {0}s: {1} · Consejo: recorta primero (Recortar) para quitar los bordes de la película."),
    ("Image prête : {0} · Retouchez-la ici, puis Exporter.", "Image ready: {0} · Retouch it here, then Export.", "Imagen lista: {0} · Retócala aquí y luego exporta."),
    ("« {0} » : non pris en charge : {1}", "“{0}”: not supported: {1}", "«{0}»: no compatible: {1}"),
    ("{0} preset(s) importé(s). {1}", "{0} preset(s) imported. {1}", "{0} preset(s) importado(s). {1}"),
    ("lecture impossible ({0})", "can't read the file ({0})", "no se puede leer el archivo ({0})"),
    ("lancement décodeur : {0}", "starting the decoder: {0}", "inicio del decodificador: {0}"),
    ("décodage abandonné après 90 s (décodeur bloqué)", "decoding aborted after 90 s (decoder stuck)", "decodificación cancelada tras 90 s (decodificador bloqueado)"),
    ("attente décodeur : {0}", "waiting for the decoder: {0}", "esperando al decodificador: {0}"),
    ("sortie du décodeur : {0}", "decoder output: {0}", "salida del decodificador: {0}"),
    // --- barre du haut
    ("Déposer les scans pour les ouvrir", "Drop scans to open them", "Suelta los escaneos para abrirlos"),
    ("Ouvrir…", "Open…", "Abrir…"),
    ("Ouvrir des scans (Ctrl+O) — ou glissez des fichiers dans la fenêtre", "Open scans (Ctrl+O), or drag files into the window", "Abrir escaneos (Ctrl+O), o arrastra archivos a la ventana"),
    ("Exporter", "Export", "Exportar"),
    ("Exporter en TIFF ou JPEG (Ctrl+E)", "Export as TIFF or JPEG (Ctrl+E)", "Exportar como TIFF o JPEG (Ctrl+E)"),
    ("Passer à la retouche  ›", "Go to retouching  ›", "Pasar al retoque  ›"),
    ("Valide la conversion et ouvre l'image positive dans Retoucher (le négatif reste inchangé)", "Confirms the conversion and opens the positive image in Retouch (the negative is left untouched)", "Confirma la conversión y abre la imagen positiva en Retocar (el negativo no se modifica)"),
    ("Ajouter ou retirer des presets de retouche", "Add or remove retouching presets", "Añadir o quitar presets de retoque"),
    ("Retoucher", "Retouch", "Retocar"),
    ("Convertir", "Convert", "Convertir"),
    ("Recadrer", "Crop", "Recortar"),
    ("Langue", "Language", "Idioma"),
    // --- fenêtre des presets
    ("Ajouter des presets (.xmp, .lrtemplate)…", "Add presets (.xmp, .lrtemplate)…", "Añadir presets (.xmp, .lrtemplate)…"),
    ("Aucun preset pour l'instant.", "No presets yet.", "Aún no hay presets."),
    ("Retirer", "Remove", "Quitar"),
    ("Le preset se choisit ensuite dans l'onglet Retouche.", "You then pick the preset in the Retouch tab.", "Luego eliges el preset en la pestaña Retoque."),
    ("{0} en attente", "{0} queued", "{0} en cola"),
    // --- panneau de droite
    ("COPIER", "COPY", "COPIAR"),
    ("COLLER", "PASTE", "PEGAR"),
    ("Applique les réglages de cette image à toutes les autres", "Apply this image's settings to all the others", "Aplica los ajustes de esta imagen a todas las demás"),
    ("RÉINIT.", "RESET", "REINIC."),
    ("Cette image est déjà un positif : les réglages de conversion sont dans le négatif d'origine.", "This image is already a positive: the conversion settings live in the original negative.", "Esta imagen ya es un positivo: los ajustes de conversión están en el negativo original."),
    ("Le négatif d'origine n'est pas ouvert.", "The original negative is not open.", "El negativo original no está abierto."),
    // --- conversion
    ("Film", "Film", "Película"),
    ("Type de film", "Film type", "Tipo de película"),
    ("Couleur", "Color", "Color"),
    ("N&B", "B&W", "B/N"),
    ("Diapo", "Slide", "Diapositiva"),
    ("Neutre", "Neutral", "Neutro"),
    ("Rendu du film", "Film look", "Aspecto de la película"),
    ("Conversion", "Conversion", "Conversión"),
    ("Précise", "Accurate", "Precisa"),
    ("Simple", "Simple", "Simple"),
    ("Générique couleur", "Generic color", "Color genérico"),
    ("N&B fin", "Fine B&W", "B/N fino"),
    ("Saturation", "Saturation", "Saturación"),
    ("Intensité des couleurs retrouvées dans le négatif", "Strength of the colors recovered from the negative", "Intensidad de los colores recuperados del negativo"),
    ("Balance blancs", "White balance", "Balance de blancos"),
    ("Aucune", "None", "Ninguna"),
    ("Sur les blancs", "On whites", "En los blancos"),
    ("Sur les tons moyens", "On midtones", "En los tonos medios"),
    ("Sur les ombres", "On shadows", "En las sombras"),
    ("Sur les hautes lumières", "On highlights", "En las altas luces"),
    ("Lumière et contraste", "Light and contrast", "Luz y contraste"),
    ("Contraste", "Contrast", "Contraste"),
    ("Contraste général de l'image convertie", "Overall contrast of the converted image", "Contraste general de la imagen convertida"),
    ("Style de tirage", "Print style", "Estilo de copia"),
    ("Tirage papier", "Paper print", "Copia en papel"),
    ("Doux", "Soft", "Suave"),
    ("Cinéma", "Cinema", "Cine"),
    ("Profond", "Deep", "Profundo"),
    ("Luminosité auto", "Auto brightness", "Brillo automático"),
    ("équilibrer l'image", "balance the image", "equilibrar la imagen"),
    ("Point noir", "Black point", "Punto negro"),
    ("Niveau pris comme noir quand les bords du film ne sont pas visibles", "Level treated as black when the film edges are not visible", "Nivel tomado como negro cuando no se ven los bordes de la película"),
    ("Point blanc", "White point", "Punto blanco"),
    ("Part des pixels les plus clairs qu'on laisse saturer en blanc", "Share of the brightest pixels allowed to clip to white", "Parte de los píxeles más claros que se dejan saturar a blanco"),
    ("Scan", "Scan", "Escaneo"),
    ("Appareil photo / standard", "Camera / standard", "Cámara / estándar"),
    ("Type de scan", "Scan type", "Tipo de escaneo"),
    ("Gamma du scan", "Scan gamma", "Gamma del escaneo"),
    ("Correction du scanner ; réglée par le type de scan", "Scanner correction; set by the scan type", "Corrección del escáner; la fija el tipo de escaneo"),
    ("Bords du film", "Film edges", "Bordes de la película"),
    ("les utiliser comme référence", "use them as a reference", "usarlos como referencia"),
    // --- retouche : invitation
    ("La retouche s'applique à une image, pas au fichier RAW.", "Retouching works on an image, not on the RAW file.", "El retoque se aplica a una imagen, no al archivo RAW."),
    ("Réglez d'abord la conversion (étape 2), puis passez à la retouche : l'image positive s'ouvre ici, avec le pinceau correcteur (poussières) et tous les réglages de retouche.", "First set up the conversion (step 2), then go to retouching: the positive image opens here, with the healing brush (dust) and all the retouching controls.", "Primero ajusta la conversión (paso 2) y luego pasa al retoque: la imagen positiva se abre aquí, con el pincel corrector (polvo) y todos los ajustes de retoque."),
    ("PASSER À LA RETOUCHE  ›", "GO TO RETOUCHING  ›", "PASAR AL RETOQUE  ›"),
    // --- retouche : pinceau
    ("Pinceau correcteur", "Healing brush", "Pincel corrector"),
    ("TERMINER", "DONE", "TERMINAR"),
    ("ACTIVER LE PINCEAU", "ENABLE BRUSH", "ACTIVAR PINCEL"),
    ("Corrige les poussières : un clic par point, clic droit pour retirer", "Fixes dust: one click per spot, right-click to remove", "Corrige el polvo: un clic por punto, clic derecho para quitar"),
    ("Taille", "Size", "Tamaño"),
    ("Annuler le dernier", "Undo last", "Deshacer el último"),
    ("Tout effacer", "Clear all", "Borrar todo"),
    ("Clic : corriger · clic droit : retirer · molette : zoom · glisser : déplacer", "Click: fix · right-click: remove · wheel: zoom · drag: pan", "Clic: corregir · clic derecho: quitar · rueda: zoom · arrastrar: mover"),
    ("Zoomez, puis cliquez sur une poussière pour la corriger.", "Zoom in, then click a dust spot to fix it.", "Haz zoom y haz clic en una mota de polvo para corregirla."),
    ("{0} point(s) corrigé(s)", "{0} spot(s) fixed", "{0} punto(s) corregido(s)"),
    ("Pinceau correcteur · zoom ×{0} · {1} point(s)", "Healing brush · zoom ×{0} · {1} spot(s)", "Pincel corrector · zoom ×{0} · {1} punto(s)"),
    // --- retouche : preset
    ("{0} (modifié)", "{0} (modified)", "{0} (modificado)"),
    ("Aucun", "None", "Ninguno"),
    ("Aucun preset ajouté.", "No preset added.", "Ningún preset añadido."),
    ("Ajouter…", "Add…", "Añadir…"),
    // --- retouche : réglages
    ("Lumière", "Light", "Luz"),
    ("Exposition", "Exposure", "Exposición"),
    ("Hautes lumières", "Highlights", "Altas luces"),
    ("Ombres", "Shadows", "Sombras"),
    ("Blancs", "Whites", "Blancos"),
    ("Noirs", "Blacks", "Negros"),
    ("Température", "Temperature", "Temperatura"),
    ("Teinte", "Tint", "Matiz"),
    ("Courbe des tons", "Tone curve", "Curva de tonos"),
    ("Rouge", "Red", "Rojo"),
    ("Vert", "Green", "Verde"),
    ("Bleu", "Blue", "Azul"),
    ("Glisser : déplacer un point · Glisser dans le vide : en ajouter un · Double-clic : le supprimer", "Drag: move a point · Drag on empty space: add one · Double-click: delete it", "Arrastrar: mover un punto · Arrastrar en vacío: añadir uno · Doble clic: eliminarlo"),
    ("Réinitialiser cette courbe", "Reset this curve", "Restablecer esta curva"),
    ("Détail", "Detail", "Detalle"),
    ("Clarté", "Clarity", "Claridad"),
    ("Dehaze", "Dehaze", "Quitar neblina"),
    ("Netteté", "Sharpening", "Nitidez"),
    ("Rayon netteté", "Sharpen radius", "Radio de nitidez"),
    ("Bruit luminance", "Luminance noise", "Ruido de luminancia"),
    ("Bruit couleur", "Color noise", "Ruido de color"),
    ("Effets", "Effects", "Efectos"),
    ("Taille du grain", "Grain size", "Tamaño del grano"),
    ("Vignettage", "Vignetting", "Viñeteado"),
    ("Virage partiel", "Split toning", "Tonos divididos"),
    ("Teinte ombres", "Shadow hue", "Matiz de sombras"),
    ("Sat. ombres", "Shadow sat.", "Sat. sombras"),
    ("Teinte hautes", "Highlight hue", "Matiz de altas luces"),
    ("Sat. hautes", "Highlight sat.", "Sat. altas luces"),
    ("Balance", "Balance", "Balance"),
    ("Teinte ombres vert", "Shadow tint", "Tinte de sombras"),
    ("Étalonnage des couleurs", "Color grading", "Gradación de color"),
    ("Médiums", "Midtones", "Medios tonos"),
    ("Luminance", "Luminance", "Luminancia"),
    ("Zones de tons", "Tone regions", "Regiones tonales"),
    ("Sombres", "Darks", "Oscuros"),
    ("Claires", "Lights", "Claros"),
    ("Seuil ombres", "Shadow split", "Umbral de sombras"),
    ("Seuil médiums", "Midtone split", "Umbral de medios"),
    ("Seuil hautes", "Highlight split", "Umbral de altas luces"),
    ("Teinte, saturation, luminance", "Hue, saturation, luminance", "Matiz, saturación, luminancia"),
    ("Jaune", "Yellow", "Amarillo"),
    ("Orange", "Orange", "Naranja"),
    ("Grain", "Grain", "Grano"),
    ("Texture", "Texture", "Textura"),
    ("Violet", "Purple", "Violeta"),
    ("L'export applique la retouche et produit un TIFF 16 bits (profil sRGB).", "Export applies the retouching and produces a 16-bit TIFF (sRGB profile).", "La exportación aplica el retoque y produce un TIFF de 16 bits (perfil sRGB)."),
    // --- pellicule et outils
    ("RETOUCHE", "RETOUCH", "RETOQUE"),
    ("NÉG", "NEG", "NEG"),
    ("Ouvrir d'autres scans", "Open more scans", "Abrir más escaneos"),
    ("Rotation 90° à gauche", "Rotate 90° left", "Girar 90° a la izquierda"),
    ("Rotation 90° à droite", "Rotate 90° right", "Girar 90° a la derecha"),
    ("Miroir horizontal", "Flip horizontally", "Voltear horizontalmente"),
    ("Tracer la zone à garder : retire les bords de la pellicule avant l'analyse", "Draw the area to keep: removes the film borders before analysis", "Dibuja la zona a conservar: quita los bordes de la película antes del análisis"),
    ("Recadré", "Cropped", "Recortado"),
    ("Annuler le recadrage", "Undo crop", "Deshacer el recorte"),
    ("Dézoomer (molette)", "Zoom out (wheel)", "Alejar (rueda)"),
    ("Zoomer (molette)", "Zoom in (wheel)", "Acercar (rueda)"),
    ("Ajuster", "Fit", "Ajustar"),
    ("Afficher l'image entière (double-clic)", "Show the whole image (double-click)", "Mostrar la imagen completa (doble clic)"),
    ("Analyser", "Analyze", "Analizar"),
    ("Relancer l'analyse en pleine résolution", "Re-run the analysis at full resolution", "Repetir el análisis a resolución completa"),
    ("Comparer", "Compare", "Comparar"),
    ("Avant", "Before", "Antes"),
    ("Retouché", "Retouched", "Retocado"),
    ("Converti", "Converted", "Convertido"),
    ("Touche N : converti / original", "N key: converted / original", "Tecla N: convertido / original"),
    ("CONVERTI", "CONVERTED", "CONVERTIDO"),
    ("Recadré · {0} × {1}", "Cropped · {0} × {1}", "Recortado · {0} × {1}"),
    // --- recadrage
    ("Cadre suggéré : ajustez-le avec les poignées, puis Appliquer.", "Suggested frame: adjust it with the handles, then Apply.", "Marco sugerido: ajústalo con los tiradores y pulsa Aplicar."),
    ("Glissez les poignées pour ajuster, le cadre pour le déplacer.", "Drag the handles to adjust, the frame to move it.", "Arrastra los tiradores para ajustar, el marco para moverlo."),
    ("Tracez la zone à garder, sans les bords de la pellicule.", "Draw the area to keep, without the film borders.", "Dibuja la zona a conservar, sin los bordes de la película."),
    ("Tout garder", "Keep all", "Conservar todo"),
    ("Ne pas recadrer", "Don't crop", "No recortar"),
    ("Annuler", "Cancel", "Cancelar"),
    ("Échap", "Esc", "Esc"),
    ("Appliquer", "Apply", "Aplicar"),
    ("Entrée", "Enter", "Intro"),
    ("Recadrage suggéré pour cette image", "Suggested crop for this image", "Recorte sugerido para esta imagen"),
    ("Ignorer", "Ignore", "Ignorar"),
    ("Modifier le cadre suggéré avant de l'appliquer", "Edit the suggested frame before applying it", "Editar el marco sugerido antes de aplicarlo"),
    // --- accueil
    ("Chargement du scan…", "Loading scan…", "Cargando escaneo…"),
    ("Ouvrez un scan de négatif", "Open a negative scan", "Abre el escaneo de un negativo"),
    ("Glissez des fichiers dans la fenêtre, ou parcourez vos dossiers.", "Drag files into the window, or browse your folders.", "Arrastra archivos a la ventana o explora tus carpetas."),
    ("Ouvrir un scan…", "Open a scan…", "Abrir un escaneo…"),
    ("RAW (RAF, NEF, CR3, ARW, DNG…)  ·  TIFF 16 bits  ·  JPEG", "RAW (RAF, NEF, CR3, ARW, DNG…)  ·  16-bit TIFF  ·  JPEG", "RAW (RAF, NEF, CR3, ARW, DNG…)  ·  TIFF de 16 bits  ·  JPEG"),
    ("Histogramme", "Histogram", "Histograma"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_no_duplicate_keys_or_empty_text() {
        let mut seen = std::collections::HashSet::new();
        for &(fr, en, es) in TABLE {
            assert!(seen.insert(fr), "clé en double : {fr}");
            assert!(!en.is_empty() && !es.is_empty(), "traduction vide : {fr}");
        }
    }

    #[test]
    fn placeholders_match_in_every_language() {
        for &(fr, en, es) in TABLE {
            for i in 0..4 {
                let p = format!("{{{i}}}");
                let n = fr.matches(&p).count();
                assert_eq!(n, en.matches(&p).count(), "{fr}");
                assert_eq!(n, es.matches(&p).count(), "{fr}");
            }
        }
    }

    /// Every literal wrapped in `t("…")` / `tf("…", …)` in the GUI is in the table.
    #[test]
    fn every_translated_literal_is_in_the_table() {
        let src = include_str!("main.rs");
        let mut missing = Vec::new();
        for call in ["t(\"", "tf(\""] {
            let mut rest = src;
            while let Some(i) = rest.find(call) {
                let before = rest[..i].chars().last();
                let after = &rest[i + call.len()..];
                if let Some(end) = after.find('"') {
                    // ignore identifiers ending in t/tf (e.g. `format(`), keep real calls
                    let real = !matches!(before, Some(c) if c.is_alphanumeric() || c == '_');
                    let text = &after[..end];
                    if real && !TABLE.iter().any(|&(fr, _, _)| fr == text) {
                        missing.push(text.to_string());
                    }
                }
                rest = after;
            }
        }
        assert!(missing.is_empty(), "textes sans traduction : {missing:#?}");
    }

    #[test]
    fn languages_switch() {
        set_lang(Lang::En);
        assert_eq!(t("Annuler"), "Cancel");
        set_lang(Lang::Es);
        assert_eq!(t("Annuler"), "Cancelar");
        set_lang(Lang::Fr);
        assert_eq!(t("Annuler"), "Annuler");
        assert_eq!(tf("{0} en attente", &["3".to_string()]), "3 en attente");
        set_lang(Lang::En);
        assert_eq!(tf("{0} en attente", &["3".to_string()]), "3 queued");
        assert_eq!(t("texte inconnu"), "texte inconnu");
    }
}
