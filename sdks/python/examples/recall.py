from superaligned import Client

with Client("http://127.0.0.1:8787") as client:
    client.graphs.apply(
        "default",
        [
            {
                "op": "write",
                "content": "Use PostgreSQL for the project datastore.",
                "category": "decision",
            }
        ],
        idempotency_key="datastore-decision",
    )
    recall = client.recalls.run("Which datastore do we use?", with_memories=True)
    print(recall.context)
    for memory in recall.memories or []:
        print(memory.id, memory.content)
