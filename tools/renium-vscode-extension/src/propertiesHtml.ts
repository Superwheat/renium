import * as vscode from "vscode";
import * as fs from "fs";
import * as path from "path";
const THEME_CSS = `
:root,
body.vscode-light {
	--renium-webview-foreground: #000;
}

body.vscode-dark,
body.vscode-high-contrast {
	--renium-webview-foreground: #fff;
}

body.vscode-high-contrast[data-vscode-theme-name*="light" i],
body.vscode-high-contrast[data-vscode-theme-id*="light" i] {
	--renium-webview-foreground: #000;
}

body {
	color: var(--renium-webview-foreground) !important;
	--vscode-foreground: var(--renium-webview-foreground);
	--vscode-sideBar-foreground: var(--renium-webview-foreground);
	--vscode-input-foreground: var(--renium-webview-foreground);
	--vscode-list-inactiveSelectionForeground: var(--renium-webview-foreground);
	--vscode-list-activeSelectionForeground: var(--renium-webview-foreground);
	--vscode-menu-foreground: var(--renium-webview-foreground);
	--vscode-menu-selectionForeground: var(--renium-webview-foreground);
	--vscode-dropdown-foreground: var(--renium-webview-foreground);
	--vscode-descriptionForeground: var(--renium-webview-foreground);
	--vscode-textLink-foreground: var(--renium-webview-foreground);
	--vscode-button-foreground: var(--renium-webview-foreground);
	--vscode-button-secondaryForeground: var(--renium-webview-foreground);
	--vscode-badge-foreground: var(--renium-webview-foreground);
}

body * {
	color: var(--renium-webview-foreground);
}
`;

const TOPBAR = '<div class="topbar"><input id="filter" class="filter" type="text" placeholder="Filter Properties" spellcheck="false" /></div>';

export function getPropertiesHtml(extensionUri: vscode.Uri): string {
    const htmlPath = path.join(extensionUri.fsPath, "resources", "properties.html");
    const cssPath = path.join(extensionUri.fsPath, "resources", "properties.css");
    const sortersPath = path.join(extensionUri.fsPath, "resources", "robloxPropertySorters.js");

    let cssContent = '';
    try {
        cssContent = fs.readFileSync(cssPath, 'utf8');
    } catch (cssError) {
        console.error("Failed to read properties.css:", cssError);
        cssContent = `body { background: red; color: white; }`;
    }

    let sortersContent = '';
    try {
        sortersContent = fs.readFileSync(sortersPath, 'utf8');
    } catch (sortersError) {
        console.error("Failed to read robloxPropertySorters.js:", sortersError);
        sortersContent = '';
    }

    try {
        let htmlContent = fs.readFileSync(htmlPath, 'utf8');

        const styleTag = `<style>${THEME_CSS}${cssContent}</style>`;
        const sortersScriptTag = `<script>\n${sortersContent}\n</script>`;
        htmlContent = htmlContent.replace('[[themeStyle]]', '');
        htmlContent = htmlContent.replace('<link href="[[styleUri]]" rel="stylesheet">', styleTag);
        htmlContent = htmlContent.replace('<script>', `${sortersScriptTag}\n<script>`);
        htmlContent = htmlContent.replace('[[topbarHtml]]', TOPBAR);

        return htmlContent;
    } catch (error) {
        console.error("Failed to read properties.html:", error);
        return `<!DOCTYPE html>
<html>
<head>
	<meta charset="UTF-8">
	<meta name="viewport" content="width=device-width, initial-scale=1.0">
	<title>Properties</title>
	<style>${THEME_CSS}${cssContent}</style>
</head>
<body>
	<div class="root">
		${TOPBAR}
		<div id="scroller" class="scroller">
			<div id="properties-container">Failed to load properties interface</div>
		</div>
	</div>
</body>
</html>`;
    }
}
