mod build;
pub mod test;

use crate::build::Burden;
pub use rayon::prelude::*;
use tokio::main;
use Static::{Alexia, Events};

#[main]
pub async fn main() -> Events<()> {
    Burden::run(Burden::aggregation()).await?;
    Ok(())
}
