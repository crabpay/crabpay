import {initPreferences} from "./i18n";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import "./dashboard.css";

initPreferences();
const root = document.getElementById("root");
if (!root) throw new Error("Dashboard root is missing");
createRoot(root).render(<App />);
