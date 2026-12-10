from superaligned import Client

with Client("http://127.0.0.1:8787") as client:
    client.remember(
        "Use PostgreSQL for primary application storage.",
        type="decision",
        idempotency_key="datastore-decision",
    )
    recall = client.recall("Which database do we use?", with_memories=True)
    print(recall.context)
    for memory in recall.memories or []:
        print(memory.id, memory.content)
