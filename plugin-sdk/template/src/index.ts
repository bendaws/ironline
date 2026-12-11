/// <reference path="../../relined.d.ts" />
// If you copy this template out of the Relined repo, copy relined.d.ts next
// to it and fix the path above.

relined.log(`${relined.manifest.name} ${relined.manifest.version} loaded`);
relined.ui.toast(`Hello from ${relined.manifest.name}!`);

relined.onUnload(() => {
    relined.log('bye');
});
