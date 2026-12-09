/**
 * The Ironline mark, used for the Ironline settings zone (and anywhere else
 * Ironline needs its own glyph). Drop the real mark into ironline-mark.svg —
 * a 24×24 viewBox drawn with `currentColor` keeps it tinted like the lucide
 * icons around it. See BRANDING.md.
 */
import React from 'react';
import markSvg from './ironline-mark.svg?raw';

const inner = markSvg
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(/<script[\s\S]*?<\/script>/gi, '')
    .replace(/\son\w+="[^"]*"/gi, '');

export const IronlineMark: React.FC<{ size?: number; className?: string; 'aria-hidden'?: boolean | 'true' }> = ({ size = 16, className, ...rest }) => (
    <span
        className={`ironline-mark${className ? ` ${className}` : ''}`}
        style={{ display: 'inline-flex', width: size, height: size, lineHeight: 0 }}
        aria-hidden={rest['aria-hidden'] ?? true}
        // Static, bundled asset (sanitised above) — never user input.
        dangerouslySetInnerHTML={{ __html: inner.replace('<svg', `<svg width="${size}" height="${size}"`) }}
    />
);
