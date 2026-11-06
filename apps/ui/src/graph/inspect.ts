export const bareEntityName = (name: string): string =>
  name.replace(/^(?:project|person|company|agent):\s*(?=\S)/iu, "");
