/// Camera transport state (issue #7) — the shape the backend's
/// `transport_state`/`transport_command` commands return. Shared by
/// TransportPanel (which owns sending commands and polling the deck) and the
/// preview panel's overlay (which polls read-only for its status pill), so
/// both read the same type without either owning the other's state.

export type TransportState =
  | "playing"
  | "paused"
  | "stopped"
  | "fastForwarding"
  | "rewinding";
