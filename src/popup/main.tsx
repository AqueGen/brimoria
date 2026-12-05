import React from "react";
import ReactDOM from "react-dom/client";
import { initialPresentation } from "../state/presentation";
import { Popup } from "./Popup";
import { initialAccountOrder } from "../state/accountOrder";
import { backendReady, call, devState } from "../state/tauri";
import { RenderBoundary } from "../components/RenderBoundary";

await backendReady();
const [initial, initialOrder] = await Promise.all([initialPresentation(), initialAccountOrder()]);

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <RenderBoundary fixtureError={devState() === "render-crash"}
      onBack={() => void call("open_main", { accounts: true }).catch(() => {})}>
      <Popup initial={initial} initialOrder={initialOrder} />
    </RenderBoundary>
  </React.StrictMode>,
);
