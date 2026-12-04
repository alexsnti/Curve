//! Interface translations. English is the default; French and Spanish are selectable.
//!
//! The strings written in the code are the English texts: `t("Open…")` returns the
//! text in the current language. A text missing from the table is shown in English.
//! Texts with values use numbered placeholders: `tf("{0} queued", &[n.to_string()])`.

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
    let saved = pref_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| Lang::from_code(&s));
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
    T.get_or_init(|| TABLE.iter().map(|&(en, fr, es)| (en, (fr, es))).collect())
}

/// Text in the current language.
pub fn t<'a>(en: &'a str) -> &'a str {
    match lang() {
        Lang::En => en,
        l => match table().get(en) {
            Some(&(fr, es)) => {
                if l == Lang::Fr {
                    fr
                } else {
                    es
                }
            }
            None => en,
        },
    }
}

/// Text with `{0}`, `{1}`… replaced by `args`.
pub fn tf(en: &str, args: &[String]) -> String {
    let mut s = t(en).to_string();
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), a);
    }
    s
}

/// (English, French, Spanish). English is the text written in the code.
const TABLE: &[(&str, &str, &str)] = &[
    // --- same in all three languages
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
    ("lens profile", "profil d'objectif", "perfil de objetivo"),
    ("chromatic aberration", "aberrations chromatiques", "aberración cromática"),
    // --- status and messages
    ("File too large to be a Lightroom preset.", "Fichier trop gros pour être un preset Lightroom.", "Archivo demasiado grande para ser un preset de Lightroom."),
    ("Not supported: {0}", "Non pris en charge : {0}", "No compatible: {0}"),
    ("No recognized Lightroom settings in this file.", "Aucun réglage Lightroom reconnu dans ce fichier.", "No se reconoce ningún ajuste de Lightroom en este archivo."),
    ("No file open.", "Aucun fichier ouvert.", "Ningún archivo abierto."),
    ("Suggested crop applied. You can still change it with Crop.", "Recadrage suggéré appliqué. Modifiable avec Recadrer.", "Recorte sugerido aplicado. Aún puedes cambiarlo con Recortar."),
    ("All files", "Tous les fichiers", "Todos los archivos"),
    ("Loading…", "Chargement…", "Cargando…"),
    ("Preparing the image for retouching…", "Préparation de l'image à retoucher…", "Preparando la imagen para retocar…"),
    ("Exporting at full size…", "Export plein format en cours…", "Exportando a tamaño completo…"),
    ("Full-resolution analysis running…", "Analyse pleine résolution en cours…", "Análisis a resolución completa en curso…"),
    ("Settings copied.", "Réglages copiés.", "Ajustes copiados."),
    ("Settings pasted.", "Réglages collés.", "Ajustes pegados."),
    ("Settings synced to {0} other image(s).", "Réglages synchronisés sur {0} autre(s) image(s).", "Ajustes sincronizados en {0} imagen(es) más."),
    ("Loading ({0}s): {1}", "Chargement ({0}s) : {1}", "Carga ({0}s): {1}"),
    ("Decoder crashed ({0}s): unknown error", "Crash du décodeur ({0}s) : erreur inconnue", "Fallo del decodificador ({0}s): error desconocido"),
    ("crashed while preparing the image", "crash pendant la génération", "fallo al preparar la imagen"),
    ("crashed during export", "crash pendant l'export", "fallo durante la exportación"),
    ("Preparing the image: {0}", "Préparation de l'image : {0}", "Preparación de la imagen: {0}"),
    ("Export done: {0}", "Export terminé : {0}", "Exportación terminada: {0}"),
    ("Export: {0}", "Export : {0}", "Exportación: {0}"),
    ("Analysis {0}×{1} — dmin=[{2}] dmax=[{3}]", "Analyse {0}×{1} — dmin=[{2}] dmax=[{3}]", "Análisis {0}×{1} — dmin=[{2}] dmax=[{3}]"),
    ("Analysis: crash ({0}s)", "Analyse : crash ({0}s)", "Análisis: fallo ({0}s)"),
    ("Loaded in {0}s: {1} · Tip: crop first (Crop) to remove the film borders.", "Chargé en {0}s : {1} · Conseil : recadrez d'abord (Recadrer) pour retirer les bords de la pellicule.", "Cargado en {0}s: {1} · Consejo: recorta primero (Recortar) para quitar los bordes de la película."),
    ("Image ready: {0} · Retouch it here, then Export.", "Image prête : {0} · Retouchez-la ici, puis Exporter.", "Imagen lista: {0} · Retócala aquí y luego exporta."),
    ("“{0}”: not supported: {1}", "« {0} » : non pris en charge : {1}", "«{0}»: no compatible: {1}"),
    ("{0} preset(s) imported. {1}", "{0} preset(s) importé(s). {1}", "{0} preset(s) importado(s). {1}"),
    ("can't read the file ({0})", "lecture impossible ({0})", "no se puede leer el archivo ({0})"),
    ("starting the decoder: {0}", "lancement décodeur : {0}", "inicio del decodificador: {0}"),
    ("decoding aborted after 90 s (decoder stuck)", "décodage abandonné après 90 s (décodeur bloqué)", "decodificación cancelada tras 90 s (decodificador bloqueado)"),
    ("waiting for the decoder: {0}", "attente décodeur : {0}", "esperando al decodificador: {0}"),
    ("decoder output: {0}", "sortie du décodeur : {0}", "salida del decodificador: {0}"),
    // --- top bar
    ("Drop scans to open them", "Déposer les scans pour les ouvrir", "Suelta los escaneos para abrirlos"),
    ("Open…", "Ouvrir…", "Abrir…"),
    ("Open scans (Ctrl+O), or drag files into the window", "Ouvrir des scans (Ctrl+O) — ou glissez des fichiers dans la fenêtre", "Abrir escaneos (Ctrl+O), o arrastra archivos a la ventana"),
    ("Export", "Exporter", "Exportar"),
    ("Export as TIFF or JPEG (Ctrl+E)", "Exporter en TIFF ou JPEG (Ctrl+E)", "Exportar como TIFF o JPEG (Ctrl+E)"),
    ("Go to retouching  ›", "Passer à la retouche  ›", "Pasar al retoque  ›"),
    ("Confirms the conversion and opens the positive image in Retouch (the negative is left untouched)", "Valide la conversion et ouvre l'image positive dans Retoucher (le négatif reste inchangé)", "Confirma la conversión y abre la imagen positiva en Retocar (el negativo no se modifica)"),
    ("Add or remove retouching presets", "Ajouter ou retirer des presets de retouche", "Añadir o quitar presets de retoque"),
    ("Retouch", "Retoucher", "Retocar"),
    ("Convert", "Convertir", "Convertir"),
    ("Crop", "Recadrer", "Recortar"),
    ("Language", "Langue", "Idioma"),
    // --- presets window
    ("Add presets (.xmp, .lrtemplate)…", "Ajouter des presets (.xmp, .lrtemplate)…", "Añadir presets (.xmp, .lrtemplate)…"),
    ("No presets yet.", "Aucun preset pour l'instant.", "Aún no hay presets."),
    ("Remove", "Retirer", "Quitar"),
    ("You then pick the preset in the Retouch tab.", "Le preset se choisit ensuite dans l'onglet Retouche.", "Luego eliges el preset en la pestaña Retoque."),
    ("{0} queued", "{0} en attente", "{0} en cola"),
    // --- right panel
    ("COPY", "COPIER", "COPIAR"),
    ("PASTE", "COLLER", "PEGAR"),
    ("Apply this image's settings to all the others", "Applique les réglages de cette image à toutes les autres", "Aplica los ajustes de esta imagen a todas las demás"),
    ("RESET", "RÉINIT.", "REINIC."),
    ("This image is already a positive: the conversion settings live in the original negative.", "Cette image est déjà un positif : les réglages de conversion sont dans le négatif d'origine.", "Esta imagen ya es un positivo: los ajustes de conversión están en el negativo original."),
    ("The original negative is not open.", "Le négatif d'origine n'est pas ouvert.", "El negativo original no está abierto."),
    // --- conversion
    ("Film", "Film", "Película"),
    ("Film type", "Type de film", "Tipo de película"),
    ("Color", "Couleur", "Color"),
    ("B&W", "N&B", "B/N"),
    ("Slide", "Diapo", "Diapositiva"),
    ("Neutral", "Neutre", "Neutro"),
    ("Film look", "Rendu du film", "Aspecto de la película"),
    ("Conversion", "Conversion", "Conversión"),
    ("Density", "Densité", "Densidad"),
    ("Generic color", "Générique couleur", "Color genérico"),
    ("Fine B&W", "N&B fin", "B/N fino"),
    ("Saturation", "Saturation", "Saturación"),
    ("Strength of the colors recovered from the negative", "Intensité des couleurs retrouvées dans le négatif", "Intensidad de los colores recuperados del negativo"),
    ("White balance", "Balance blancs", "Balance de blancos"),
    ("Off", "Aucune", "Ninguna"),
    ("On whites", "Sur les blancs", "En los blancos"),
    ("On midtones", "Sur les tons moyens", "En los tonos medios"),
    ("On shadows", "Sur les ombres", "En las sombras"),
    ("On highlights", "Sur les hautes lumières", "En las altas luces"),
    ("Light and contrast", "Lumière et contraste", "Luz y contraste"),
    ("Contrast", "Contraste", "Contraste"),
    ("Overall contrast of the converted image", "Contraste général de l'image convertie", "Contraste general de la imagen convertida"),
    ("Print style", "Style de tirage", "Estilo de copia"),
    ("Paper print", "Tirage papier", "Copia en papel"),
    ("Soft", "Doux", "Suave"),
    ("Cinema", "Cinéma", "Cine"),
    ("Deep", "Profond", "Profundo"),
    ("Auto brightness", "Luminosité auto", "Brillo automático"),
    ("balance the image", "équilibrer l'image", "equilibrar la imagen"),
    ("Black point", "Point noir", "Punto negro"),
    ("Level treated as black when the film edges are not visible", "Niveau pris comme noir quand les bords du film ne sont pas visibles", "Nivel tomado como negro cuando no se ven los bordes de la película"),
    ("White point", "Point blanc", "Punto blanco"),
    ("Share of the brightest pixels allowed to clip to white", "Part des pixels les plus clairs qu'on laisse saturer en blanc", "Parte de los píxeles más claros que se dejan saturar a blanco"),
    ("Scan", "Scan", "Escaneo"),
    ("Camera / standard", "Appareil photo / standard", "Cámara / estándar"),
    ("Scan type", "Type de scan", "Tipo de escaneo"),
    ("Scan gamma", "Gamma du scan", "Gamma del escaneo"),
    ("Scanner correction; set by the scan type", "Correction du scanner ; réglée par le type de scan", "Corrección del escáner; la fija el tipo de escaneo"),
    ("Film edges", "Bords du film", "Bordes de la película"),
    ("use them as a reference", "les utiliser comme référence", "usarlos como referencia"),
    // --- retouch: invitation
    ("Retouching works on an image, not on the RAW file.", "La retouche s'applique à une image, pas au fichier RAW.", "El retoque se aplica a una imagen, no al archivo RAW."),
    ("First set up the conversion (step 2), then go to retouching: the positive image opens here, with the healing brush (dust) and all the retouching controls.", "Réglez d'abord la conversion (étape 2), puis passez à la retouche : l'image positive s'ouvre ici, avec le pinceau correcteur (poussières) et tous les réglages de retouche.", "Primero ajusta la conversión (paso 2) y luego pasa al retoque: la imagen positiva se abre aquí, con el pincel corrector (polvo) y todos los ajustes de retoque."),
    ("GO TO RETOUCHING  ›", "PASSER À LA RETOUCHE  ›", "PASAR AL RETOQUE  ›"),
    // --- retouch: healing brush
    ("Healing brush", "Pinceau correcteur", "Pincel corrector"),
    ("DONE", "TERMINER", "TERMINAR"),
    ("ENABLE BRUSH", "ACTIVER LE PINCEAU", "ACTIVAR PINCEL"),
    ("Fixes dust: one click per spot, right-click to remove", "Corrige les poussières : un clic par point, clic droit pour retirer", "Corrige el polvo: un clic por punto, clic derecho para quitar"),
    ("Size", "Taille", "Tamaño"),
    ("Undo last", "Annuler le dernier", "Deshacer el último"),
    ("Clear all", "Tout effacer", "Borrar todo"),
    ("Click: fix · right-click: remove · wheel: zoom · drag: pan", "Clic : corriger · clic droit : retirer · molette : zoom · glisser : déplacer", "Clic: corregir · clic derecho: quitar · rueda: zoom · arrastrar: mover"),
    ("Zoom in, then click a dust spot to fix it.", "Zoomez, puis cliquez sur une poussière pour la corriger.", "Haz zoom y haz clic en una mota de polvo para corregirla."),
    ("{0} spot(s) fixed", "{0} point(s) corrigé(s)", "{0} punto(s) corregido(s)"),
    ("Healing brush · zoom ×{0} · {1} spot(s)", "Pinceau correcteur · zoom ×{0} · {1} point(s)", "Pincel corrector · zoom ×{0} · {1} punto(s)"),
    // --- retouch: preset
    ("{0} (modified)", "{0} (modifié)", "{0} (modificado)"),
    ("None", "Aucun", "Ninguno"),
    ("No preset added.", "Aucun preset ajouté.", "Ningún preset añadido."),
    ("Add…", "Ajouter…", "Añadir…"),
    // --- retouch: adjustments
    ("Light", "Lumière", "Luz"),
    ("Exposure", "Exposition", "Exposición"),
    ("Highlights", "Hautes lumières", "Altas luces"),
    ("Shadows", "Ombres", "Sombras"),
    ("Whites", "Blancs", "Blancos"),
    ("Blacks", "Noirs", "Negros"),
    ("Temperature", "Température", "Temperatura"),
    ("Tint", "Teinte", "Matiz"),
    ("Tone curve", "Courbe des tons", "Curva de tonos"),
    ("Red", "Rouge", "Rojo"),
    ("Green", "Vert", "Verde"),
    ("Blue", "Bleu", "Azul"),
    ("Drag: move a point · Drag on empty space: add one · Double-click: delete it", "Glisser : déplacer un point · Glisser dans le vide : en ajouter un · Double-clic : le supprimer", "Arrastrar: mover un punto · Arrastrar en vacío: añadir uno · Doble clic: eliminarlo"),
    ("Reset this curve", "Réinitialiser cette courbe", "Restablecer esta curva"),
    ("Detail", "Détail", "Detalle"),
    ("Clarity", "Clarté", "Claridad"),
    ("Dehaze", "Dehaze", "Quitar neblina"),
    ("Sharpening", "Netteté", "Nitidez"),
    ("Sharpen radius", "Rayon netteté", "Radio de nitidez"),
    ("Luminance noise", "Bruit luminance", "Ruido de luminancia"),
    ("Color noise", "Bruit couleur", "Ruido de color"),
    ("Effects", "Effets", "Efectos"),
    ("Grain size", "Taille du grain", "Tamaño del grano"),
    ("Vignetting", "Vignettage", "Viñeteado"),
    ("Split toning", "Virage partiel", "Tonos divididos"),
    ("Shadow hue", "Teinte ombres", "Matiz de sombras"),
    ("Shadow sat.", "Sat. ombres", "Sat. sombras"),
    ("Highlight hue", "Teinte hautes", "Matiz de altas luces"),
    ("Highlight sat.", "Sat. hautes", "Sat. altas luces"),
    ("Balance", "Balance", "Balance"),
    ("Shadow tint", "Teinte ombres vert", "Tinte de sombras"),
    ("Color grading", "Étalonnage des couleurs", "Gradación de color"),
    ("Midtones", "Médiums", "Medios tonos"),
    ("Luminance", "Luminance", "Luminancia"),
    ("Tone regions", "Zones de tons", "Regiones tonales"),
    ("Darks", "Sombres", "Oscuros"),
    ("Lights", "Claires", "Claros"),
    ("Shadow split", "Seuil ombres", "Umbral de sombras"),
    ("Midtone split", "Seuil médiums", "Umbral de medios"),
    ("Highlight split", "Seuil hautes", "Umbral de altas luces"),
    ("Hue, saturation, luminance", "Teinte, saturation, luminance", "Matiz, saturación, luminancia"),
    ("Look", "Rendu", "Aspecto"),
    ("Green-magenta", "Vert-magenta", "Verde-magenta"),
    ("Warm or cool the whole image: negative is cooler, positive warmer", "Réchauffe ou refroidit toute l'image : négatif = plus froid, positif = plus chaud", "Calienta o enfría toda la imagen: negativo = más frío, positivo = más cálido"),
    ("Shifts the image toward green (negative) or magenta (positive)", "Décale l'image vers le vert (négatif) ou le magenta (positif)", "Desplaza la imagen hacia el verde (negativo) o el magenta (positivo)"),
    ("Color channels", "Canaux de couleur", "Canales de color"),
    ("All", "Tous", "Todos"),
    ("Shifts every color along the hue wheel, in degrees", "Décale toutes les couleurs sur le cercle des teintes, en degrés", "Desplaza todos los colores por el círculo cromático, en grados"),
    ("Saturation of the look; grays stay untouched", "Saturation du rendu ; les gris restent intacts", "Saturación del aspecto; los grises no se tocan"),
    ("Vivid", "Vif", "Vivo"),
    ("Warm", "Chaud", "Cálido"),
    ("Bright", "Lumineux", "Luminoso"),
    ("Custom", "Personnalisé", "Personalizado"),
    ("Yellow", "Jaune", "Amarillo"),
    ("Orange", "Orange", "Naranja"),
    ("Grain", "Grain", "Grano"),
    ("Texture", "Texture", "Textura"),
    ("Purple", "Violet", "Violeta"),
    ("Export applies the retouching and produces a 16-bit TIFF (sRGB profile).", "L'export applique la retouche et produit un TIFF 16 bits (profil sRGB).", "La exportación aplica el retoque y produce un TIFF de 16 bits (perfil sRGB)."),
    // --- filmstrip and tools
    ("RETOUCH", "RETOUCHE", "RETOQUE"),
    ("NEG", "NÉG", "NEG"),
    ("Open more scans", "Ouvrir d'autres scans", "Abrir más escaneos"),
    ("Rotate 90° left", "Rotation 90° à gauche", "Girar 90° a la izquierda"),
    ("Rotate 90° right", "Rotation 90° à droite", "Girar 90° a la derecha"),
    ("Flip horizontally", "Miroir horizontal", "Voltear horizontalmente"),
    ("Draw the area to keep: removes the film borders before analysis", "Tracer la zone à garder : retire les bords de la pellicule avant l'analyse", "Dibuja la zona a conservar: quita los bordes de la película antes del análisis"),
    ("Cropped", "Recadré", "Recortado"),
    ("Undo crop", "Annuler le recadrage", "Deshacer el recorte"),
    ("Zoom out (wheel)", "Dézoomer (molette)", "Alejar (rueda)"),
    ("Zoom in (wheel)", "Zoomer (molette)", "Acercar (rueda)"),
    ("Fit", "Ajuster", "Ajustar"),
    ("Show the whole image (double-click)", "Afficher l'image entière (double-clic)", "Mostrar la imagen completa (doble clic)"),
    ("Analyze", "Analyser", "Analizar"),
    ("Re-run the analysis at full resolution", "Relancer l'analyse en pleine résolution", "Repetir el análisis a resolución completa"),
    ("Compare", "Comparer", "Comparar"),
    ("Before", "Avant", "Antes"),
    ("Retouched", "Retouché", "Retocado"),
    ("Converted", "Converti", "Convertido"),
    ("N key: converted / original", "Touche N : converti / original", "Tecla N: convertido / original"),
    ("CONVERTED", "CONVERTI", "CONVERTIDO"),
    ("Cropped · {0} × {1}", "Recadré · {0} × {1}", "Recortado · {0} × {1}"),
    // --- crop
    ("Suggested frame: adjust it with the handles, then Apply.", "Cadre suggéré : ajustez-le avec les poignées, puis Appliquer.", "Marco sugerido: ajústalo con los tiradores y pulsa Aplicar."),
    ("Drag the handles to adjust, the frame to move it.", "Glissez les poignées pour ajuster, le cadre pour le déplacer.", "Arrastra los tiradores para ajustar, el marco para moverlo."),
    ("Draw the area to keep, without the film borders.", "Tracez la zone à garder, sans les bords de la pellicule.", "Dibuja la zona a conservar, sin los bordes de la película."),
    ("Keep all", "Tout garder", "Conservar todo"),
    ("Don't crop", "Ne pas recadrer", "No recortar"),
    ("Cancel", "Annuler", "Cancelar"),
    ("Esc", "Échap", "Esc"),
    ("Apply", "Appliquer", "Aplicar"),
    ("Enter", "Entrée", "Intro"),
    ("Suggested crop for this image", "Recadrage suggéré pour cette image", "Recorte sugerido para esta imagen"),
    ("Ignore", "Ignorer", "Ignorar"),
    ("Edit the suggested frame before applying it", "Modifier le cadre suggéré avant de l'appliquer", "Editar el marco sugerido antes de aplicarlo"),
    // --- welcome screen
    ("Loading scan…", "Chargement du scan…", "Cargando escaneo…"),
    ("Open a negative scan", "Ouvrez un scan de négatif", "Abre el escaneo de un negativo"),
    ("Drag files into the window, or browse your folders.", "Glissez des fichiers dans la fenêtre, ou parcourez vos dossiers.", "Arrastra archivos a la ventana o explora tus carpetas."),
    ("Open a scan…", "Ouvrir un scan…", "Abrir un escaneo…"),
    ("RAW (RAF, NEF, CR3, ARW, DNG…)  ·  16-bit TIFF  ·  JPEG", "RAW (RAF, NEF, CR3, ARW, DNG…)  ·  TIFF 16 bits  ·  JPEG", "RAW (RAF, NEF, CR3, ARW, DNG…)  ·  TIFF de 16 bits  ·  JPEG"),
    ("Histogram", "Histogramme", "Histograma"),
    // print rendering
    ("Print", "Tirage", "Copia"),
    ("Paper", "Papier", "Papel"),
    ("Curve RA-4 (uncalibrated)", "Curve RA-4 (non calibré)", "Curve RA-4 (sin calibrar)"),
    ("Load…", "Charger…", "Cargar…"),
    ("Paper fitted on a color chart (curve calib --model print --fit --paper-out)", "Papier ajusté sur une mire couleur (curve calib --model print --fit --paper-out)", "Papel ajustado con una carta de color (curve calib --model print --fit --paper-out)"),
    ("Paper exposure", "Exposition papier", "Exposición del papel"),
    ("Enlarger exposure in stops: more exposure gives a darker print", "Exposition sous l'agrandisseur, en diaphs : plus d'exposition donne un tirage plus sombre", "Exposición en la ampliadora, en pasos: más exposición da una copia más oscura"),
    ("Paper grade", "Grade du papier", "Grado del papel"),
    ("Paper contrast: above 1 is harder, below 1 softer", "Contraste du papier : au-dessus de 1 plus dur, en dessous plus doux", "Contraste del papel: por encima de 1 más duro, por debajo más suave"),
    ("Yellow filter", "Filtre jaune", "Filtro amarillo"),
    ("Enlarger filtration in density (0.10 = 10 CC): more yellow makes the print bluer", "Filtrage de l'agrandisseur en densité (0,10 = 10 CC) : plus de jaune rend le tirage plus bleu", "Filtrado de la ampliadora en densidad (0,10 = 10 CC): más amarillo hace la copia más azul"),
    ("Magenta filter", "Filtre magenta", "Filtro magenta"),
    ("Enlarger filtration in density (0.10 = 10 CC): more magenta makes the print greener", "Filtrage de l'agrandisseur en densité (0,10 = 10 CC) : plus de magenta rend le tirage plus vert", "Filtrado de la ampliadora en densidad (0,10 = 10 CC): más magenta hace la copia más verde"),
    ("Advanced", "Avancé", "Avanzado"),
    ("Cyan filter", "Filtre cyan", "Filtro cian"),
    ("Usually left at 0 in a lab; more cyan makes the print redder", "Laissé à 0 d'habitude au labo ; plus de cyan rend le tirage plus rouge", "Normalmente en 0 en el laboratorio; más cian hace la copia más roja"),
    ("Auto filtration", "Filtrage auto", "Filtrado automático"),
    ("neutral midtones", "tons moyens neutres", "tonos medios neutros"),
    ("Sets exposure and filtration so the midtones print as a neutral 18 % gray; the sliders then correct it", "Règle exposition et filtrage pour que les tons moyens sortent en gris neutre 18 % ; les curseurs corrigent ensuite ce réglage", "Ajusta exposición y filtrado para que los tonos medios salgan gris neutro 18 %; los controles corrigen luego ese ajuste"),
    ("file too large", "fichier trop volumineux", "archivo demasiado grande"),
    ("Paper loaded: {0}", "Papier chargé : {0}", "Papel cargado: {0}"),
    ("Cannot load the paper {0}: {1}", "Impossible de charger le papier {0} : {1}", "No se puede cargar el papel {0}: {1}"),
    ("Roll", "Pellicule", "Carrete"),
    ("Print the whole roll alike", "Tirer toute la pellicule pareil", "Copiar todo el carrete igual"),
    ("One filtration for every open frame, set on the roll's median midtones, as a lab prints a roll; each frame keeps its sliders as corrections", "Un même filtrage pour toutes les images ouvertes, réglé sur les tons moyens médians de la pellicule, comme un labo tire une pellicule ; chaque image garde ses curseurs comme corrections", "Un mismo filtrado para todos los fotogramas abiertos, ajustado a los tonos medios medianos del carrete, como un laboratorio copia un carrete; cada fotograma conserva sus controles como correcciones"),
    ("shared filtration", "filtrage commun", "filtrado común"),
    ("This frame alone", "Cette image seule", "Solo este fotograma"),
    ("Filter this frame on its own midtones again", "Filtrer de nouveau cette image sur ses propres tons moyens", "Volver a filtrar este fotograma según sus propios tonos medios"),
    ("No color negative to print.", "Aucun négatif couleur à tirer.", "Ningún negativo en color que copiar."),
    ("Shared filtration on {0} frame(s) of the roll.", "Filtrage commun appliqué à {0} image(s) de la pellicule.", "Filtrado común aplicado a {0} fotograma(s) del carrete."),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_no_duplicate_keys_or_empty_text() {
        let mut seen = std::collections::HashSet::new();
        for &(en, fr, es) in TABLE {
            assert!(seen.insert(en), "duplicate key: {en}");
            assert!(!fr.is_empty() && !es.is_empty(), "empty translation: {en}");
        }
    }

    #[test]
    fn placeholders_match_in_every_language() {
        for &(en, fr, es) in TABLE {
            for i in 0..4 {
                let p = format!("{{{i}}}");
                let n = en.matches(&p).count();
                assert_eq!(n, fr.matches(&p).count(), "{en}");
                assert_eq!(n, es.matches(&p).count(), "{en}");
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
                    // skip identifiers that merely end in t/tf (e.g. `format(`)
                    let real = !matches!(before, Some(c) if c.is_alphanumeric() || c == '_');
                    let text = &after[..end];
                    if real && !TABLE.iter().any(|&(en, _, _)| en == text) {
                        missing.push(text.to_string());
                    }
                }
                rest = after;
            }
        }
        assert!(
            missing.is_empty(),
            "texts without a translation: {missing:#?}"
        );
    }

    #[test]
    fn languages_switch() {
        set_lang(Lang::En);
        assert_eq!(t("Cancel"), "Cancel");
        assert_eq!(tf("{0} queued", &["3".to_string()]), "3 queued");
        set_lang(Lang::Es);
        assert_eq!(t("Cancel"), "Cancelar");
        set_lang(Lang::Fr);
        assert_eq!(t("Cancel"), "Annuler");
        assert_eq!(tf("{0} queued", &["3".to_string()]), "3 en attente");
        assert_eq!(t("unknown text"), "unknown text");
        set_lang(Lang::En);
    }
}
