import { defineRpcContract } from "@get-bb/plugin-sdk";
import { z } from "zod";

export const MAX_PORT_PATHS = 32;

export const listeningPortSchema = z
  .object({
    port: z.number().int().min(1).max(65535),
    address: z.string(),
    pid: z.number().int().positive(),
    command: z.string(),
    path: z.string(),
  })
  .strict();
export type ListeningPort = z.infer<typeof listeningPortSchema>;

const pathsSchema = z.array(z.string().min(1)).min(1).max(MAX_PORT_PATHS);

export const listeningPortsResultSchema = z
  .object({
    supported: z.boolean(),
    ports: z.array(listeningPortSchema),
  })
  .strict();
export type ListeningPortsResult = z.infer<typeof listeningPortsResultSchema>;

export const workspaceHostContract = defineRpcContract({
  listeningPorts: {
    input: z.object({ paths: pathsSchema }).strict(),
    output: listeningPortsResultSchema,
  },
});

export const workspaceRpcContract = defineRpcContract({
  listeningPorts: {
    input: z
      .object({ hostId: z.string().min(1), paths: pathsSchema })
      .strict(),
    output: listeningPortsResultSchema,
  },
});
