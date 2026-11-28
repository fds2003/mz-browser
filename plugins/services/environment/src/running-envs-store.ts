import { create } from 'zustand';
import { invoke } from '@/lib/tauri';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import type { EnvConnectionPayload, EnvironmentStatus } from './types';

export const ENV_CONNECTION_STATUS_EVENT = 'env-connection-status';
export const ENV_LAUNCH_FAILED_EVENT = 'environment.launch_failed';

interface LaunchFailedPayload {
  env_uuid?: string;
  stage?: string;
  error?: string;
}

interface RunningEnvsState {
  statusCache: Map<string, EnvironmentStatus>;
  errorCache: Map<string, string>;
  shakeCache: Map<string, number>;
  isRunning: (envId: string) => boolean;
  isStarting: (envId: string) => boolean;
  isStopping: (envId: string) => boolean;
  getStatus: (envId: string) => EnvironmentStatus | undefined;
  setStatus: (envId: string, status: EnvironmentStatus) => void;
  setError: (envId: string, message: string) => void;
  clearError: (envId: string) => void;
  triggerShake: (envId: string) => void;
  isShaking: (envId: string) => boolean;
  refreshStatus: (envId: string) => Promise<void>;
  refreshAllStatuses: () => Promise<void>;
  initListener: () => Promise<() => void>;
}

export const useRunningEnvsStore = create<RunningEnvsState>((set, get) => ({
  statusCache: new Map(),
  errorCache: new Map(),
  shakeCache: new Map(),

  isRunning: (envId) => get().statusCache.get(envId) === 'running',
  isStarting: (envId) => get().statusCache.get(envId) === 'starting',
  isStopping: (envId) => get().statusCache.get(envId) === 'stopping',
  getStatus: (envId) => get().statusCache.get(envId),

  setStatus: (envId, status) => {
    set((state) => {
      const next = new Map(state.statusCache);
      next.set(envId, status);
      let nextErrors = state.errorCache;
      if ((status === 'running' || status === 'starting') && state.errorCache.has(envId)) {
        nextErrors = new Map(state.errorCache);
        nextErrors.delete(envId);
      }
      return { statusCache: next, errorCache: nextErrors };
    });
  },

  setError: (envId, message) => {
    set((state) => {
      const nextErrors = new Map(state.errorCache);
      nextErrors.set(envId, message);
      const nextStatus = new Map(state.statusCache);
      nextStatus.set(envId, 'error');
      return { errorCache: nextErrors, statusCache: nextStatus };
    });
  },

  clearError: (envId) => {
    set((state) => {
      if (!state.errorCache.has(envId)) return state;
      const nextErrors = new Map(state.errorCache);
      nextErrors.delete(envId);
      return { errorCache: nextErrors };
    });
  },

  triggerShake: (envId) => {
    set((state) => {
      const next = new Map(state.shakeCache);
      next.set(envId, Date.now());
      return { shakeCache: next };
    });

    setTimeout(() => {
      set((state) => {
        const next = new Map(state.shakeCache);
        next.delete(envId);
        return { shakeCache: next };
      });
    }, 500);
  },

  isShaking: (envId) => {
    const timestamp = get().shakeCache.get(envId);
    return !!timestamp && Date.now() - timestamp < 500;
  },

  refreshStatus: async (envId) => {
    try {
      const status = await invoke<EnvironmentStatus | null>('get_environment_status', {
        envUuid: envId,
      });

      set((state) => {
        const next = new Map(state.statusCache);
        if (status) {
          next.set(envId, status);
        } else {
          next.delete(envId);
        }
        let nextErrors = state.errorCache;
        if ((status === 'running' || status === 'starting') && state.errorCache.has(envId)) {
          nextErrors = new Map(state.errorCache);
          nextErrors.delete(envId);
        }
        return { statusCache: next, errorCache: nextErrors };
      });
    } catch (error) {
      console.error(`[EnvironmentService] Failed to refresh status for ${envId}:`, error);
    }
  },

  refreshAllStatuses: async () => {
    try {
      const statuses = await invoke<Record<string, EnvironmentStatus>>(
        'get_all_environment_statuses'
      );
      set({ statusCache: new Map(Object.entries(statuses)) });
    } catch (error) {
      console.error('[EnvironmentService] Failed to refresh all statuses:', error);
    }
  },

  initListener: async () => {
    await get().refreshAllStatuses();

    const unlistenConn = await listen<EnvConnectionPayload>(ENV_CONNECTION_STATUS_EVENT, async (event) => {
      const { env_id, status, error } = event.payload;
      if (status === 'error' && error) {
        const prev = get().errorCache.get(env_id);
        get().setError(env_id, error);
        if (prev !== error) {
          toast.error(`浏览器启动/连接异常: ${error}`);
        }
      }
      await get().refreshStatus(env_id);
    });

    const unlistenLaunchFailed = await listen<LaunchFailedPayload>(ENV_LAUNCH_FAILED_EVENT, async (event) => {
      const envId = event.payload.env_uuid;
      const errMsg = event.payload.error || '浏览器启动失败';
      if (envId) {
        const prev = get().errorCache.get(envId);
        get().setError(envId, errMsg);
        if (prev !== errMsg) {
          toast.error(`启动失败: ${errMsg}`);
        }
      } else {
        toast.error(`启动失败: ${errMsg}`);
      }
    });

    return () => {
      unlistenConn();
      unlistenLaunchFailed();
    };
  },
}));
