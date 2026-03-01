import "./app.css";
import LoginPage from "./LoginPage.svelte";
import { mount } from "svelte";

mount(LoginPage, { target: document.getElementById("login-root")! });
