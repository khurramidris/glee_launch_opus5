import { create } from "zustand";
import type { DatabaseBackup, DiagnosticsSnapshot, TurnTelemetryRecord } from "../types";

const MAX_TURN_TELEMETRY_RECORDS = 20;

interface DiagnosticsState {
  snapshot: DiagnosticsSnapshot | null;
  loadingDiagnostics: boolean;
  exportingDiagnostics: boolean;
  creatingDatabaseBackup: boolean;
  restoringDatabase: boolean;
  databaseBackups: DatabaseBackup[];
  lastTurnTelemetry: TurnTelemetryRecord | null;
  recentTurnTelemetry: TurnTelemetryRecord[];

  setSnapshot: (snapshot: DiagnosticsSnapshot | null) => void;
  setLoadingDiagnostics: (loading: boolean) => void;
  setExportingDiagnostics: (exporting: boolean) => void;
  setCreatingDatabaseBackup: (creating: boolean) => void;
  setRestoringDatabase: (restoring: boolean) => void;
  setDatabaseBackups: (backups: DatabaseBackup[]) => void;
  recordTurnTelemetry: (record: TurnTelemetryRecord) => void;
}

export const diagnosticsStore = create<DiagnosticsState>()((set) => ({
  snapshot: null,
  loadingDiagnostics: false,
  exportingDiagnostics: false,
  creatingDatabaseBackup: false,
  restoringDatabase: false,
  databaseBackups: [],
  lastTurnTelemetry: null,
  recentTurnTelemetry: [],

  setSnapshot: (snapshot) => set({ snapshot }),
  setLoadingDiagnostics: (loadingDiagnostics) => set({ loadingDiagnostics }),
  setExportingDiagnostics: (exportingDiagnostics) => set({ exportingDiagnostics }),
  setCreatingDatabaseBackup: (creatingDatabaseBackup) => set({ creatingDatabaseBackup }),
  setRestoringDatabase: (restoringDatabase) => set({ restoringDatabase }),
  setDatabaseBackups: (databaseBackups) => set({ databaseBackups }),
  recordTurnTelemetry: (record) =>
    set((state) => ({
      lastTurnTelemetry: record,
      recentTurnTelemetry: [record, ...state.recentTurnTelemetry].slice(
        0,
        MAX_TURN_TELEMETRY_RECORDS,
      ),
    })),
}));

export const useDiagnosticsStore = diagnosticsStore;
