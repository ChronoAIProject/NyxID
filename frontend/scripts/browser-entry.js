import "./app-entry-hint.js";
import { initialLanguage } from "../src/i18n/language.ts";

// Public pages own their document language. Only the private shell reads this.
document.documentElement.dataset.bootLanguage = initialLanguage();
