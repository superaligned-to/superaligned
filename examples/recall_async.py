import asyncio

from bfm import AsyncClient


async def main() -> None:
    async with AsyncClient("http://127.0.0.1:8787", namespace="team") as client:
        await client.memories.write(
            "Use PostgreSQL for the project datastore.",
            "decision",
            idempotency_key="datastore-decision",
        )
        recall = await client.recalls.run("Which datastore do we use?", with_memories=True)
        print(recall.context)


asyncio.run(main())
