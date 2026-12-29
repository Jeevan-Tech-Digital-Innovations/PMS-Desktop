import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, toAppError } from "../../lib/backend";
import type { Project, TaskNode, TaskRef } from "../../lib/types";

export type Level = { label: string; options: TaskNode[]; selectedId: number | null };
export type Client = { key: string; name: string };
type Slot = { options: TaskNode[]; selectedId: number | null };

const LABELS = ["Task", "Sub-task", "Sub-sub-task"];
export const levelLabel = (i: number): string => LABELS[Math.min(i, LABELS.length - 1)];

const NO_CLIENT: Client = { key: "none", name: "No client" };

/** The id when PMS has one, else the name (older projects only carry the client's name). */
const clientOf = (p: Project): Client => {
  const name = p.clientName?.trim();
  if (p.clientId !== undefined) return { key: `id:${p.clientId}`, name: name || `Client ${p.clientId}` };
  return name ? { key: `name:${name.toLowerCase()}`, name } : NO_CLIENT;
};

/** Clients of the assigned projects, by name; projects without a client come last. */
export function clientsOf(projects: Project[]): Client[] {
  const byKey = new Map(projects.map((p) => [clientOf(p).key, clientOf(p)]));
  return [...byKey.values()].sort((a, b) => Number(a === NO_CLIENT) - Number(b === NO_CLIENT) || a.name.localeCompare(b.name));
}

/**
 * Client -> Project -> Task -> Sub-task -> Sub-sub-task. A level appears only when the node selected
 * above it `hasChildren`. Stale responses (from a selection that was changed meanwhile) are dropped.
 */
export function useCascade() {
  const [allProjects, setProjects] = useState<Project[]>([]);
  const [pickedClient, setPickedClient] = useState<string | null>(null);
  const [projectId, setProjectId] = useState<number | null>(null);
  const [slots, setSlots] = useState<Slot[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const token = useRef(0);
  /** Repeats the request that failed last. */
  const failed = useRef<(() => void) | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let live = true;
    setLoading(true);
    api
      .listProjects()
      .then((p) => live && setProjects(p))
      .catch((e) => {
        if (!live) return;
        failed.current = () => setAttempt((n) => n + 1);
        setError(toAppError(e).message);
      })
      .finally(() => live && setLoading(false));
    return () => {
      live = false;
    };
  }, [attempt]);

  const retry = useCallback(() => {
    const again = failed.current;
    failed.current = null;
    if (!again) return;
    setError(null);
    again();
  }, []);

  const selectProject = useCallback(function select(id: number | null) {
    const mine = ++token.current;
    failed.current = null;
    setProjectId(id);
    setSlots([]);
    setError(null);
    if (id === null) return;
    setLoading(true);
    api
      .listTasks(id)
      .then((tasks) => token.current === mine && setSlots([{ options: tasks, selectedId: null }]))
      .catch((e) => {
        if (token.current !== mine) return;
        failed.current = () => select(id);
        setError(toAppError(e).message);
      })
      .finally(() => token.current === mine && setLoading(false));
  }, []);

  const clients = useMemo(() => clientsOf(allProjects), [allProjects]);
  // Nothing to choose with a single client.
  const clientKey = clients.length === 1 ? clients[0].key : pickedClient;
  const projects = useMemo(() => allProjects.filter((p) => clientOf(p).key === clientKey), [allProjects, clientKey]);

  const selectClient = useCallback(
    (key: string | null) => {
      setPickedClient(key);
      selectProject(null);
      setLoading(false);
    },
    [selectProject],
  );

  const selectNode = useCallback(
    (level: number, id: number | null) => {
      ++token.current;
      failed.current = null;
      setError(null);
      setSlots((prev) => prev.slice(0, level + 1).map((s, i) => (i === level ? { ...s, selectedId: id } : s)));
      if (id === null) return;
      const node = slots[level]?.options.find((n) => n.id === id);
      if (!node?.hasChildren) return;
      const load = () => {
        const current = ++token.current;
        setLoading(true);
        api
          .listSubtasks(id)
          .then((children) => token.current === current && setSlots((prev) => [...prev.slice(0, level + 1), { options: children, selectedId: null }]))
          .catch((e) => {
            if (token.current !== current) return;
            failed.current = load;
            setError(toAppError(e).message);
          })
          .finally(() => token.current === current && setLoading(false));
      };
      load();
    },
    [slots],
  );

  const levels: Level[] = useMemo(
    () => slots.filter((s) => s.options.length > 0).map((s, i) => ({ label: levelLabel(i), options: s.options, selectedId: s.selectedId })),
    [slots],
  );

  /** The deepest selected node as a TaskRef, or null. */
  const task: TaskRef | null = useMemo(() => {
    const project = projects.find((p) => p.id === projectId);
    if (!project) return null;
    const chain: TaskNode[] = [];
    for (const s of slots) {
      const node = s.options.find((n) => n.id === s.selectedId);
      if (!node) break;
      chain.push(node);
    }
    const leaf = chain[chain.length - 1];
    if (!leaf) return null;
    return { taskId: leaf.id, title: leaf.title, projectId: project.id, projectName: project.name, path: chain.map((n) => n.title) };
  }, [projects, projectId, slots]);

  return { clients, clientKey, selectClient, projects, projectId, levels, loading, error, task, selectProject, selectNode, retry };
}
