import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./index.css";
import { apply_theme, read_theme } from "./utils/theme";

apply_theme(read_theme());

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);

