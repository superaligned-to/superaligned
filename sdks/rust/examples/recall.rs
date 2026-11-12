//! Write a memory and recall it for a prompt against a local BFM server.

#![expect(clippy::print_stdout, reason = "an example prints its result")]

use bfm::{Client, Recall, Write};

#[tokio::main]
async fn main() -> Result<(), bfm::Error> {
    let client = Client::builder("http://127.0.0.1:8787")
        .namespace("team")
        .build()?;

    client
        .memories()
        .write(&Write::new(
            "Use PostgreSQL for the project datastore.",
            "decision",
        ))
        .await?;

    let recall = client
        .recalls()
        .run(&Recall::new("Which datastore do we use?").with_memories(true))
        .await?;

    println!("{}", recall.context);
    for memory in recall.memories.unwrap_or_default() {
        println!("{}  {}", memory.id, memory.content);
    }
    Ok(())
}
