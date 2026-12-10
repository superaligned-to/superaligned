import asyncio

from superaligned import AsyncClient


async def main() -> None:
    async with AsyncClient("http://127.0.0.1:8787") as client:
        await client.remember(
            "Use PostgreSQL for primary application storage.",
            type="decision",
            idempotency_key="datastore-decision",
        )
        recall = await client.recall("Which database do we use?", with_memories=True)
        print(recall.context)


asyncio.run(main())
