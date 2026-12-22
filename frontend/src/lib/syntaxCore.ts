/*
 * The highlighter itself (lowlight: highlight.js's ~35 common languages),
 * loaded on demand by lib/syntax.ts so no page pays for it until code
 * is shown.
 */
import { common, createLowlight } from "lowlight";

export const lowlight = createLowlight(common);
