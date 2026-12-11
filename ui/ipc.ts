import { invoke } from "@tauri-apps/api/core";
export const desktop = "__TAURI_INTERNALS__" in window;
export interface Folder {
  name: string;
  path: string;
}
export interface Entry {
  name: string;
  path: string;
  directory: boolean;
}
export async function call<T>(
  command: string,
  args?: Record<string, unknown>,
): Promise<T> {
  if (!desktop)
    throw new Error("Open the desktop app to access your local folder.");
  return invoke<T>(command, args);
}
