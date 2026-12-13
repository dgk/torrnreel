fn main() -> anyhow::Result<()> {
    torrnreel::init_media()?;
    println!("TorrNReel initialized");
    Ok(())
}
