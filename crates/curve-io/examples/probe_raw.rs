//! Affiche ce que rawler sait de la colorimétrie d'un RAW.
fn main() {
    let p = std::env::args().nth(1).expect("chemin RAW");
    let raw = rawler::decode_file(&p).expect("decode");
    println!("modèle : {} {}", raw.camera.make, raw.camera.model);
    println!("photometric : {:?}", raw.photometric);
    println!("wb_coeffs : {:?}", raw.wb_coeffs);
    println!("cam_to_xyz_normalized : {:?}", raw.cam_to_xyz_normalized());
    println!("black : {:?} white : {:?}", raw.blacklevel, raw.whitelevel);
}
