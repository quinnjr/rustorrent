import "./app.css";
import AddTorrentsPopup from "./components/AddTorrentsPopup.svelte";
import { mount } from "svelte";

mount(AddTorrentsPopup, { target: document.getElementById("add-torrents-root")! });
