// Entry for mockups.html: the canvas design mockups. Dev only: `npm run dev`, then /mockups.html.
// `vite build` does not emit this page, and scripts/ui-smoke.sh checks that it is not served.

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { Mockups } from "./Mockups";
import "./mockups.css";

const root = document.getElementById("root");
if (!root) {
  throw new Error("mockups.html has no #root element");
}

createRoot(root).render(
  <StrictMode>
    <Mockups />
  </StrictMode>,
);
