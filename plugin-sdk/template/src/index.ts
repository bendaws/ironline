/// <reference path="../../ironline.d.ts" />
// If you copy this template out of the Ironline repo, copy ironline.d.ts next
// to it and fix the path above.

ironline.log(`${ironline.manifest.name} ${ironline.manifest.version} loaded`);
ironline.ui.toast(`Hello from ${ironline.manifest.name}!`);

ironline.onUnload(() => {
    ironline.log('bye');
});
