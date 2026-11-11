import { checkGpu, invoke } from "./tauri.ts";

void checkGpu().then((gpu) => invoke<void>("report_gpu", { gpu }));
