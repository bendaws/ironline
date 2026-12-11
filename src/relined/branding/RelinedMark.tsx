/**
 * The Relined mark, used for the Relined settings zone (and anywhere else
 * Relined needs its own glyph). relined-mark.svg is a 24×24 viewBox drawn with
 * `currentColor`, so it is tinted like the lucide icons around it; it is built
 * from build-assets/relined-icon.svg.
 */
import React from 'react';
import markSvg from './relined-mark.svg?raw';

const inner = markSvg
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(/<script[\s\S]*?<\/script>/gi, '')
    .replace(/\son\w+="[^"]*"/gi, '');

export const RelinedMark: React.FC<{ size?: number; className?: string; 'aria-hidden'?: boolean | 'true' }> = ({ size = 16, className, ...rest }) => (
    <span
        className={`relined-mark${className ? ` ${className}` : ''}`}
        style={{ display: 'inline-flex', width: size, height: size, lineHeight: 0 }}
        aria-hidden={rest['aria-hidden'] ?? true}
        // Static, bundled asset (sanitised above) — never user input.
        dangerouslySetInnerHTML={{ __html: inner.replace('<svg', `<svg width="${size}" height="${size}"`) }}
    />
);
