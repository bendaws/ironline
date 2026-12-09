// Must be the first import of the renderer: it defines window.electronAPI
// (and friends) before any upstream module reads them.
import './preload.generated';
