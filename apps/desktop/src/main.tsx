import { createRoot } from "react-dom/client";
import { ErrorBoundary } from "./shared/ui/ErrorBoundary";
import { App } from "./app/App";
import "./shared/ui/tokens.css";
import "./shared/ui/spatial.css";
import "./app/shell.css";
import "./app/styles.css";

const root = document.getElementById("root");
if (!root) throw new Error("ModHub mount element is missing");

function reportReactFailure() {
  console.error("ModHub UI_FAILURE");
}

createRoot(root, {
  onCaughtError: reportReactFailure,
  onUncaughtError: reportReactFailure,
  onRecoverableError: reportReactFailure,
}).render(
  <ErrorBoundary>
    <App />
  </ErrorBoundary>,
);
