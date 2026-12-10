#![expect(clippy::print_stdout, reason = "an example prints its result")]

use superaligned::{Client, Recall, Remember};

#[tokio::main]
async fn main() -> Result<(), superaligned::Error> {
    let client = Client::new("http://127.0.0.1:8787")?;

    client
        .remember(Remember::new("Use PostgreSQL for primary application storage.").kind("decision"))
        .await?;

    let recall = client
        .recall(Recall::new("Which database do we use?").with_memories(true))
        .await?;

    println!("{}", recall.context);
    for memory in recall.memories.unwrap_or_default() {
        println!("{}  {}", memory.id, memory.content);
    }
    Ok(())
}
