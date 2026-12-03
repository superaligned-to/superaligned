from superaligned import Client
from superaligned.aclp import AclpMemoryConfig, recall_for_input

with Client("http://127.0.0.1:8787") as client:
    reply = recall_for_input(
        client,
        {
            "sessionId": "session-1",
            "content": [{"type": "text", "text": "Which datastore do we use?"}],
        },
        AclpMemoryConfig(limit=5),
    )
    print(reply)
