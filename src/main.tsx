import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { initialPresentation } from "./state/presentation";
import { initialAccountOrder } from "./state/accountOrder";
import { backendReady, call, devState } from "./state/tauri";
import { RenderBoundary } from "./components/RenderBoundary";

await backendReady();
const [initial, initialOrder, resetPending] = await Promise.all([
  initialPresentation(), initialAccountOrder(), call<boolean>("get_local_reset_state").catch(() => false),
]);

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <RenderBoundary fixtureError={devState() === "render-crash"}>
      <App initial={initial} initialOrder={initialOrder} resetInitiallyPending={resetPending} />
    </RenderBoundary>
  </React.StrictMode>,
);
