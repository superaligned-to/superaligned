import asyncio

from superaligned import AsyncClient


async def main() -> None:
    async with AsyncClient("http://127.0.0.1:8787") as client:
        await client.graphs.apply(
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
        recall = await client.recalls.run("Which datastore do we use?", with_memories=True)
        print(recall.context)


asyncio.run(main())
