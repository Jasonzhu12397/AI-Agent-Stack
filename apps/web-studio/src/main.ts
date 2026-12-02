import { createApp } from "vue";
import { createPinia } from "pinia";
import ElementPlus from "element-plus";
import "element-plus/dist/index.css";
import "element-plus/theme-chalk/dark/css-vars.css";
import App from "./App.vue";
import "./styles.css";
import { installI18n } from "./i18n";
import { router } from "./router";
import { installAppearance } from "./settings/appearance/boot";

installAppearance();
const app = createApp(App).use(createPinia()).use(router).use(ElementPlus);
app.mount("#app");
installI18n(document.body);
