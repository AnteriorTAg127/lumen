import React from 'react';
import { createRoot } from 'react-dom/client';
import App from './App';
import { initializeTheme } from './store/useTheme';
import './styles/tokens.css';
import './styles/global.css';

initializeTheme();
createRoot(document.getElementById('root')!).render(<React.StrictMode><App/></React.StrictMode>);
